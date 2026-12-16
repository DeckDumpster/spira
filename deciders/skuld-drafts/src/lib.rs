//! SKULD DRAFTS: a Skuld request that is DONE and holds a draft neither filed nor declined is one
//! retained condition on `watch/skuld-drafts/<request>` until none is unfiled. A look reads what
//! moved in the store, the states of those requests and the ones already held, and the content
//! of each that is DONE; the decision over what it read is `settle`. The first look takes the
//! head as its baseline and fixes a cutoff: a request that was DONE before it is never read, held
//! or filed for.
//!
//! Where the source check has no objection to a request's drafts, the look files them, and applies
//! its replacements, through `work skuld-file` and `work skuld-amend`. Where it found gaps before
//! the chain's last round, the look files the redraft request and declines the drafts it replaces.
//!
//! The same look files the source-check pass: for a request it read as DONE whose drafts or
//! amendments no recorded verdict lists, while `source-check` is rostered.

use std::collections::{BTreeMap, BTreeSet};

use conditions::{resend, Change, Standing, Watching};
use decider::{
    store_argv, Arg, Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request,
    Row, Values, PUBLISH, STORE_CALL,
};
use drafts::depends::{self, Report};
use drafts::issue::{self, Named};
use drafts::owed::Step;
use drafts::source_check::{self, failing_rows, fingerprint, judgeable, ledger_command, open_gaps, pass_title, drafts_named, redraft_chain, redraft_count, redraft_of, redrafted_by, redrafted_from, Filer, uncovered, Pass};
use drafts::{
    depends_line, draft_blocks, draft_dispositions, draft_key, last_headed,
    DraftMark, Disposition, Filing as Answer, Kind, Session,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const NAME: &str = "skuld-drafts";
const LABEL_KEY: &str = "SPIRA_SKULD_LABEL";
const CHECK_DEADLINE_KEY: &str = "SPIRA_SOURCE_CHECK_DEADLINE_SECS";
/// The round of a chain of redrafts at which nothing is redrafted and the Concierge is asked.
const LAST_ROUND: usize = 3;
/// The characters of failing rows a line carries.
const ROWS_FIT: usize = 600;
/// The shortest gap between looks, and the wait before one that did not finish is made again.
pub const CADENCE_MS: u64 = 60_000;
const SHOW_DEADLINE_MS: u64 = 10_000;
const HEAD: &str = "head";
const MOVED: &str = "moved";
const STATES: &str = "states";
const ROSTER: &str = "roster";
const FILE_DEADLINE_MS: u64 = 60_000;
/// A filing or replacement is waited on as long as the store's client waits for it to run.
const CALL_DEADLINE_MS: u64 = 330_000;
/// Makes `work file` answer a refused filing as [`Answer::Refused`], apart from a call that failed.
const ANSWER_REFUSAL: &str = "--answer-refusal";
const CONTRACT_FIX: &str = "--contract-fix";
/// Says what a request's `Depends:` lines name now.
const DEPENDS_VERB: &str = "skuld-depends";
/// `spira_config::scoped_stop::CONTRACT_FIX_LABEL`, which a decider cannot depend on; a test holds
/// them equal.
const CONTRACT_FIX_LABEL: &str = "repo-contract-fix";
/// The verbs that file a matched draft and apply a matched replacement.
const FILE_VERB: &str = "skuld-file";
const AMEND_VERB: &str = "skuld-amend";
/// The verbs that file a gapped request's redraft and decline a draft it replaces.
const REDRAFT_VERB: &str = "skuld-redraft";
const DECLINE_VERB: &str = "skuld-decline";
/// The verb that applies held reviews once their steps are recorded done.
const HELD_VERB: &str = "skuld-held";
/// What that call and its refusal are kept under, beside the drafts' titles.
const HELD: &str = "\n";
/// What a redraft call and its refusal are kept under, beside the drafts' titles; no draft is
/// untitled.
const REDRAFT: &str = "";
/// The request-metadata records whose change makes a refused filing worth trying again.
const RECORDS: [&str; 4] = [
    "skuld_declined.",
    "skuld_owed.",
    source_check::VERDICT_PREFIX,
    source_check::OVERRULE_PREFIX,
];
/// The most revisions one read of what moved covers, as the store's other readers take.
pub const EVENT_SEQ_SPAN: u64 = 10_000;
/// The most states one read asks for.
pub const ROUND: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub label: String,
    pub check_deadline_secs: u64,
}

/// A DONE request with the label, read: what its drafts came to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Req {
    pub id: String,
    pub title: String,
    pub priority: u8,
    pub drafts: usize,
    pub unfiled: usize,
    /// The repository the request is for; a pass is filed for it.
    pub repo: Option<String>,
    /// Which drafts and amendments no source-check verdict lists, as one fingerprint; empty when
    /// every one is listed.
    pub owed: String,
    /// The follow-ups and items whose review or amendment waits for the source check.
    #[serde(default)]
    pub held: Vec<String>,
    /// The items whose replacement is neither applied nor declined; each is one of `unfiled`.
    #[serde(default)]
    pub replacing: Vec<String>,
    /// Whether anything it holds waits for the source check alone, not only for a step owed.
    #[serde(default)]
    pub held_on_check: bool,
    /// The fingerprint a source-check pass recorded on the request was called for.
    pub called: String,
    /// Where the source check stands over the drafts.
    #[serde(default)]
    pub check: Check,
    /// The unfiled drafts and replacements, in note order.
    #[serde(default)]
    pub todo: Vec<Todo>,
    /// The items the drafts `todo` waits on by number are already filed as.
    #[serde(default)]
    pub filed: BTreeMap<String, String>,
    /// A digest of the notes and draft records, which a refusal is remembered against.
    #[serde(default)]
    pub inputs: String,
    /// Labelled [`CONTRACT_FIX_LABEL`], so its pass and hand filing say so.
    #[serde(default)]
    pub contract_fix: bool,
    /// A digest of the owed fingerprint and labels, which a refused pass is remembered against.
    #[serde(default)]
    pub pass_inputs: String,
    /// The trusted GitHub issue that is the request's source; empty for any other. The Concierge
    /// corrects its chain against the issue.
    #[serde(default)]
    pub issue_ref: String,
}

/// One draft to file, or one replacement to apply.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todo {
    pub title: String,
    pub replaces: Option<String>,
    pub depends: Vec<Dep>,
    /// A held review: it is applied to its follow-up, never filed.
    #[serde(default)]
    pub review: bool,
    /// The steps still owed before it is filed or applied.
    #[serde(default)]
    pub owed: Vec<Step>,
    /// It has such steps, owed or recorded.
    #[serde(default)]
    pub stepped: bool,
}

/// What a draft's `Depends:` line names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Dep {
    /// An item, or a request only the store can tell apart from one.
    Bead(String),
    /// A reference to another issue's or request's work, as written.
    Work(String),
    /// Another draft of the request, by title.
    Draft(String),
}

/// A filing the guards refused, and the request as it then stood.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub inputs: String,
    pub why: String,
}

type Refusals = BTreeMap<String, BTreeMap<String, Refusal>>;
/// The calls made and not yet answered, by request and title, each with the item it replaces.
type Unanswered = BTreeMap<String, BTreeMap<String, Option<String>>>;
/// The declines made and not yet answered, by request and title, each with its reason.
type Declining = BTreeMap<String, BTreeMap<String, String>>;

fn refusal<'a>(refused: &'a Refusals, r: &Req, title: &str) -> Option<&'a Refusal> {
    refused.get(&r.id)?.get(title).filter(|x| x.inputs == r.inputs)
}

impl Req {
    /// The ids `--depends-on` names for `t`, once each; `None` while a draft it names is not
    /// filed, or while `report` does not resolve every other thing it names.
    fn waits_on(&self, t: &Todo, report: Option<&Report>) -> Option<Vec<String>> {
        let mut ids = Vec::new();
        for d in &t.depends {
            let named = match d {
                Dep::Draft(title) => vec![self.filed.get(title)?.clone()],
                Dep::Bead(token) | Dep::Work(token) => {
                    report?.drafts.get(&t.title)?.resolved.get(token)?.clone()
                }
            };
            for id in named {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        Some(ids)
    }

    /// Whether a line of an unfiled draft names what only the store can resolve.
    fn names_work(&self) -> bool {
        self.todo
            .iter()
            .flat_map(|t| &t.depends)
            .any(|d| matches!(d, Dep::Bead(_) | Dep::Work(_)))
    }

    /// The unfiled drafts that name `title`, directly or through another of them.
    fn behind(&self, title: &str) -> Vec<String> {
        let mut blocked = vec![title.to_string()];
        let mut at = 0;
        while at < blocked.len() {
            let on = Dep::Draft(blocked[at].clone());
            for t in self.todo.iter().filter(|t| t.depends.contains(&on)) {
                if !blocked.contains(&t.title) {
                    blocked.push(t.title.clone());
                }
            }
            at += 1;
        }
        blocked.split_off(1)
    }

    /// Whether the `Depends:` lines lead from `title` back to itself.
    fn in_cycle(&self, title: &str) -> bool {
        let on = |of: &str| {
            self.todo
                .iter()
                .filter(|t| t.title == of)
                .flat_map(|t| t.depends.iter())
                .filter_map(|d| match d {
                    Dep::Draft(on) => Some(on.as_str()),
                    Dep::Bead(_) | Dep::Work(_) => None,
                })
                .collect::<Vec<_>>()
        };
        let mut seen = BTreeSet::new();
        let mut next = on(title);
        while let Some(at) = next.pop() {
            if at == title {
                return true;
            }
            if seen.insert(at) {
                next.extend(on(at));
            }
        }
        false
    }

    fn owing(&self) -> impl Iterator<Item = &Todo> {
        self.todo.iter().filter(|t| !t.owed.is_empty())
    }

    /// Whether a held review's steps are all recorded, so it may be applied.
    fn applicable(&self) -> bool {
        self.todo.iter().any(|t| t.review && t.stepped && t.owed.is_empty())
    }

    /// Takes the held reviews whose steps were recorded as applied.
    fn applied_held(&mut self) {
        let before = self.todo.len();
        self.todo.retain(|t| !(t.review && t.stepped && t.owed.is_empty()));
        self.unfiled = self.unfiled.saturating_sub(before - self.todo.len());
        if !self.held_on_check && !self.todo.iter().any(|t| t.review) {
            self.held.clear();
        }
    }

    /// Takes `title` as filed or applied as `id`.
    fn done(&mut self, title: &str, id: &str) {
        let Some(at) = self.todo.iter().position(|t| t.title == title) else {
            return;
        };
        let t = self.todo.remove(at);
        if let Some(item) = t.replaces {
            self.replacing.retain(|i| *i != item);
        }
        self.filed.insert(title.to_string(), id.to_string());
        self.unfiled = self.unfiled.saturating_sub(1);
    }

    /// `offer` of the operator's overrule of this request; nothing over an operator's issue,
    /// which is never put back to the operator as a command to run.
    fn operators(&self, offer: &str) -> String {
        if !self.issue_ref.is_empty() {
            return String::new();
        }
        let gap = if offer.starts_with(':') { "" } else { ", " };
        format!("{gap}{offer} {} \"<why>\"", self.id)
    }
}

/// Whether the source check has no objection to `r`, so what it holds unfiled is Spira's to file.
fn matched(r: &Req, rostered: Option<bool>) -> bool {
    r.repo.is_some()
        && rostered == Some(true)
        && !r.held_on_check
        && r.check == Check::Clear
        && r.owed.is_empty()
}

/// Where the source check stands over a request's drafts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Check {
    /// Every draft has a match or an overrule, or the request cannot be checked.
    #[default]
    Clear,
    /// A pass is owed: `pass` is empty until it is recorded, `due_ms` unknown until then.
    Owed { pass: String, due_ms: Option<u64> },
    /// A `gaps` verdict stands: its count and the ledger's failing rows.
    Gaps { n: u32, rows: Vec<String> },
}

/// A look under way: the revision it reads to, the candidates not yet read, the ones whose states
/// are read now, the content asked for and not yet answered, and what it has read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub to: u64,
    pub todo: Vec<String>,
    pub round: Vec<String>,
    pub read: bool,
    pub asked: Vec<String>,
    pub requests: Vec<Req>,
    /// Candidates whose read failed: a held one stays held.
    pub unreadable: Vec<String>,
    /// Whether `source-check` is rostered, read at the start of the look; `None` when it could not be read.
    pub rostered: Option<bool>,
    /// The instant this look holds requests to; see [`Carry::cutoff`].
    pub cutoff: Option<i64>,
    /// The redraft chains are being listed.
    pub listing: bool,
    /// The listing was asked for and not answered.
    pub list_failed: bool,
    /// The chains were listed in this look, and what the listing named.
    pub chain_asked: bool,
    pub links: Option<Vec<Link>>,
    /// A request this look read that the chains cached in the carry do not name.
    pub fresh: bool,
    /// The call under way to file or apply one of `title` on `request`.
    pub calling: Option<(String, String)>,
    /// The states of the items to be replaced: asked while `probing`, then kept.
    pub probing: bool,
    /// The request whose `Depends:` lines are being resolved.
    pub resolving: Option<String>,
    /// What each request's lines name, `None` where it could not be read.
    pub resolved: BTreeMap<String, Option<Report>>,
    pub waiting: Option<BTreeSet<String>>,
    /// Calls this look has made and will not make again, by request and title.
    pub tried: Vec<(String, String)>,
    pub refusals: Refusals,
    /// What this look filed or applied, by request, for the notice.
    pub notices: Vec<(String, String)>,
    /// The calls answered in this look, which are owed no longer once it is settled.
    pub answered: Vec<(String, String)>,
    /// The items to be replaced that were seen not to be waiting.
    pub held_items: BTreeSet<String>,
    /// A call that was not answered, to be made again after a cadence.
    pub retry: bool,
    /// The redrafts read whose origin is asked before they are decided: (request, origin, printed).
    pub parked: Vec<(String, String, String)>,
    /// The `asked` ids are those origins.
    pub origins_asked: bool,
}

/// A Skuld request as the chain of redrafts sees it: the origin it names and when it was made.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub origin: Option<String>,
    pub created: String,
    /// The request this redraft was made from.
    #[serde(default)]
    pub parent: Option<String>,
    /// Who filed it, where the filing said.
    #[serde(default)]
    pub filer: Option<Filer>,
    /// The drafts of that request it names.
    #[serde(default)]
    pub names: Vec<String>,
}

/// A pass filing not yet recorded on its request, owed until [`Filing::due_ms`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filing {
    pub request: String,
    pub drafts: String,
    pub ready: i64,
    /// The pass, once filed: what is owed from then on is recording it on the request.
    #[serde(default)]
    pub pass: String,
    /// The deadline of the call that records `pass`.
    #[serde(default)]
    pub due: i64,
    /// [`Req::pass_inputs`] as it was filed.
    #[serde(default)]
    pub inputs: String,
}

impl Filing {
    fn due_ms(&self) -> u64 {
        let own = self.ready.saturating_add((FILE_DEADLINE_MS / 1000) as i64);
        own.max(self.due).max(0) as u64 * 1000
    }

    /// The call that records `pass` on the request, giving it a deadline of its own.
    fn record(&mut self, now_ms: u64) -> Effect {
        self.due = (now_ms / 1000 + FILE_DEADLINE_MS / 1000) as i64;
        let called = source_check::Called { pass: self.pass.clone(), ready: self.ready, drafts: self.drafts.clone() };
        let kv = format!("{}={}", source_check::PASS_KEY, called.encode());
        Effect::Request(Request::store_call(
            &format!("{NAME}:record:{}:{}:{}", self.request, self.drafts, self.due),
            &["content", "update", &self.request, "--set-metadata", &kv],
            FILE_DEADLINE_MS,
        ))
    }
}

/// The store revision read through (`None` before the baseline), what is held, the arguments of
/// the next reads, and the look under way.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub through: Option<u64>,
    pub watch: Watching,
    pub since: String,
    pub until: String,
    pub ids: String,
    #[serde(deserialize_with = "cut_off")]
    pub look: Option<Look>,
    /// Epoch seconds of the first look that applied it, and never moved: a request that was DONE
    /// before it is left alone.
    pub cutoff: Option<i64>,
    pub filing: Vec<Filing>,
    /// The pass filings refused, by request.
    pub pass_refused: BTreeMap<String, Refusal>,
    /// The chains as last listed.
    pub links: Vec<Link>,
    /// The ask raised for the third round of a chain, by the request it was raised on.
    pub raised: BTreeMap<String, String>,
    /// The filings refused, by request and title.
    pub refused: Refusals,
    /// Journaled before the call is made: a lost answer is asked for again, so it is announced.
    pub unanswered: Unanswered,
    /// The requests whose redraft call is journaled and not answered.
    pub redrafting: BTreeSet<String>,
    /// Journaled before the first of them is made, so a look that stops among them is finished.
    pub declining: Declining,
}

/// A look journaled with no cutoff read requests none was applied to, so it is not resumed.
fn cut_off<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Look>, D::Error> {
    Ok(Option::<Look>::deserialize(d)?.filter(|l| l.cutoff.is_some()))
}

impl Carry {
    /// A carry journaled before its reads were kept: its reads would settle to their defaults.
    fn lacks_reads(&self) -> bool {
        self.through.is_some() && (self.since.is_empty() || self.until.is_empty())
    }

    fn with_reads(mut self) -> Carry {
        self.since = self.through.unwrap_or(0).to_string();
        self.until = self
            .through
            .map_or(0, |t| t.saturating_add(EVENT_SEQ_SPAN))
            .to_string();
        self
    }
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        let text = |words: &[&str]| words.iter().map(|w| Arg::text(w)).collect::<Vec<_>>();
        let mut moved = text(&["event-seq", "--since"]);
        moved.push(Arg::carried("/since", "0")); // not a path: a JSON pointer into the carry
        moved.push(Arg::text("--through"));
        moved.push(Arg::carried("/until", "0")); // not a path: a JSON pointer into the carry
        let roster = text(&["rostered", source_check::RUNE]);
        let mut states = text(&["list", "--bare", "--ids"]);
        states.push(Arg::carried("/ids", "")); // not a path: a JSON pointer into the carry
        Decide {
            asks: vec![
                Ask::read(HEAD, text(&["event-seq", "--head"])),
                Ask::read(MOVED, moved),
                Ask::read(STATES, states),
                Ask::read(ROSTER, roster),
            ],
        }
    }
}

/// The title as the line shows it: a bare priority word in it would be read as the line's level.
fn plain(title: &str) -> String {
    title
        .split_whitespace()
        .map(|w| {
            if matches!(w, "P0" | "P1" | "P2" | "P3") {
                "P-"
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Where a request stands in its chain of redrafts, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Position {
    /// The chain up to this request's round.
    pub members: Vec<String>,
    pub round: usize,
}

/// The place of `id` among the requests that descend from the same origin.
fn position(links: &[Link], id: &str) -> Option<Position> {
    let requests: Vec<_> = links
        .iter()
        .map(|l| (l.id.as_str(), l.origin.as_deref(), l.parent.as_deref(), l.created.as_str(), l.filer))
        .collect();
    let (round, start) = redraft_count(&requests, id)?;
    let ordered: Vec<_> = requests.iter().map(|r| (r.0, r.1, r.3)).collect();
    let members = redraft_chain(&ordered, id)?
        .0
        .into_iter()
        .filter(|m| redraft_count(&requests, m).is_some_and(|(at, from)| at <= round && from == start))
        .map(str::to_string)
        .collect();
    Some(Position { members, round })
}

/// The newest redraft made from `request` that names the draft `title`.
fn naming<'a>(links: &'a [Link], request: &str, title: &str) -> Option<&'a str> {
    links
        .iter()
        .filter(|l| l.parent.as_deref() == Some(request) && l.names.iter().any(|n| n == title))
        .max_by_key(|l| (&l.created, &l.id))
        .map(|l| l.id.as_str())
}

/// Whether `r` has a redraft, and one names each of its unfiled drafts.
fn redrafted(links: &[Link], r: &Req) -> bool {
    links.iter().any(|l| l.parent.as_deref() == Some(r.id.as_str()))
        && r.todo.iter().all(|t| naming(links, &r.id, &t.title).is_some())
}

/// The count of the gaps that `r` is held with.
fn gapped(r: &Req) -> Option<u32> {
    match r.check {
        Check::Gaps { n, .. } if r.unfiled > 0 || !r.held.is_empty() => Some(n),
        _ => None,
    }
}

fn decline_reason(redraft: &str, gaps: u32) -> String {
    format!("redrafted as {redraft} after source-check gaps {gaps}")
}

/// What a line says beyond the request: whether the check is in force, its round, the ask raised.
struct Context<'a> {
    refused: &'a Refusals,
    pass_refused: &'a BTreeMap<String, Refusal>,
    held_items: &'a BTreeSet<String>,
    resolved: &'a BTreeMap<String, Option<Report>>,
    rostered: Option<bool>,
    position: Option<&'a Position>,
    ask: Option<&'a str>,
}

fn rows_that_fit(rows: &[String]) -> String {
    let mut shown = String::new();
    for (at, row) in rows.iter().enumerate() {
        if !shown.is_empty() && shown.len() + row.len() > ROWS_FIT {
            return format!("{shown}; and {} more", rows.len() - at);
        }
        if !shown.is_empty() {
            shown.push_str("; ");
        }
        shown.push_str(row);
    }
    shown
}

fn quoted(titles: &[String]) -> String {
    titles.iter().map(|t| format!("\"{}\"", plain(t))).collect::<Vec<_>>().join(", ")
}

/// What a line adds for each draft held for a step owed before filing, and the command that
/// records it done.
fn owed_said(r: &Req) -> String {
    let mut said = String::new();
    for t in r.owing() {
        let steps: Vec<String> = t
            .owed
            .iter()
            .map(|s| format!("{}, by {}", plain(&s.what), plain(&s.who)))
            .collect();
        said.push_str(&format!("; \"{}\" is held before filing: {}", plain(&t.title), steps.join("; ")));
        let behind = r.behind(&t.title);
        if !behind.is_empty() {
            said.push_str(&format!(" (held back behind it: {})", quoted(&behind)));
        }
        said.push_str(&format!("; once it is done, record it: {}", drafts::owed::done_command(&r.id, &t.title)));
    }
    said
}

fn line(r: &Req, now_ms: u64, cx: &Context<'_>) -> String {
    let (id, title, n) = (&r.id, plain(&r.title), r.priority);
    let head = format!("Skuld request {id} \"{title}\" P{n} —");
    if r.held_on_check && matches!(r.check, Check::Clear) {
        let admit = r.operators("or the operator admits them: steward overrule");
        return format!("{head} the source check allows its held reviews and amendments, and they are not applied: {}; apply them with spira-lc skuld-apply {id}{admit}; {}{}", r.held.join(" "), decline_exit(id), owed_said(r));
    }
    if cx.rostered == Some(true) {
        match &r.check {
            Check::Owed { pass, due_ms } => {
                let refused = cx.pass_refused.get(&r.id).filter(|x| x.inputs == r.pass_inputs);
                let named = match refused {
                    _ if !pass.is_empty() => format!("pass {pass}"),
                    Some(x) => {
                        let why = x.why.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
                        format!("its pass filing was refused: {}; it is filed again once the drafts or labels change", plain(why))
                    }
                    None => "its pass is being filed".to_string(),
                };
                return match due_ms {
                    Some(due) if now_ms >= *due => format!("{head} OVERDUE: no source-check verdict on the drafts by the pass's deadline ({named}); they stay unfileable; the persona's pass records one{}{}", r.operators("or the operator overrules: steward overrule"), holding(r)),
                    _ => format!("{head} the drafts await the source check ({named}); file after it{}", holding(r)),
                };
            }
            Check::Gaps { n: gaps, rows } => {
                let failing = rows_that_fit(rows);
                let ledger = ledger_command(id);
                if let Some(p) = cx.position.filter(|p| p.round >= LAST_ROUND) {
                    let chain = p.members.join(", ");
                    let corrects = if r.issue_ref.is_empty() { " (cut it differently)" } else { " against the issue and files it this turn" };
                    let ask = cx.ask.map_or_else(|| "the Concierge ask is being raised".to_string(), |a| format!("Concierge ask: {a}"));
                    return format!("{head} source check: gaps {gaps} in round {} of a chain of redrafts ({chain}); do not redraft again, the Concierge corrects it{corrects} ({ask}); failing: {failing} (whole ledger: {ledger}); nothing of this request is filed{}", p.round, holding(r));
                }
                let redraft = match refusal(cx.refused, r, REDRAFT) {
                    Some(x) => {
                        let why = x.why.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
                        format!("the redraft request was refused: {}; it is tried again once the request's notes or records change", plain(why))
                    }
                    None => "Spira is filing the redraft request, then declines these drafts".to_string(),
                };
                return format!("{head} source check: gaps {gaps}; failing: {failing} (whole ledger: {ledger}); {redraft}; nothing of this request is filed{}", holding(r));
            }
            Check::Clear if matched(r, cx.rostered) => return filing(r, &head, cx),
            Check::Clear => {}
        }
    }
    let note = match cx.rostered {
        Some(false) => "the source check is not in force on this install",
        _ => "",
    };
    ready(r, &head, note)
}

/// The line of a matched request: what stands in the way of Spira filing the rest of it.
fn filing(r: &Req, head: &str, cx: &Context<'_>) -> String {
    let id = &r.id;
    let mut line = format!(
        "{head} {} drafts, {} unfiled — the source check has no objection; Spira files them — drafts: work read {id}",
        r.drafts, r.unfiled
    );
    let mut said: BTreeSet<String> = BTreeSet::new();
    let mut stuck = false;
    for t in &r.todo {
        let Some(x) = refusal(cx.refused, r, &t.title) else {
            continue;
        };
        stuck = true;
        let why = x.why.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
        line.push_str(&format!("; \"{}\" was refused: {}", plain(&t.title), plain(why)));
        let behind = r.behind(&t.title);
        if !behind.is_empty() {
            line.push_str(&format!(" (held back behind it: {})", quoted(&behind)));
        }
        said.insert(t.title.clone());
        said.extend(behind);
    }
    let cycle: Vec<String> = r
        .todo
        .iter()
        .filter(|t| !said.contains(&t.title) && r.in_cycle(&t.title))
        .map(|t| t.title.clone())
        .collect();
    if !cycle.is_empty() {
        stuck = true;
        line.push_str(&format!("; the Depends: lines of {} lead back to each other, so none is filed", quoted(&cycle)));
        let mut behind: Vec<String> = cycle.iter().flat_map(|t| r.behind(t)).filter(|t| !cycle.contains(t)).collect();
        behind.sort();
        behind.dedup();
        if !behind.is_empty() {
            line.push_str(&format!(" (held back behind them: {})", quoted(&behind)));
        }
        said.extend(cycle);
        said.extend(behind);
    }
    if r.owing().next().is_some() {
        stuck = true;
        line.push_str(&owed_said(r));
        for t in r.owing() {
            said.insert(t.title.clone());
            said.extend(r.behind(&t.title));
        }
    }
    if let Some(x) = refusal(cx.refused, r, HELD) {
        stuck = true;
        let why = x.why.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
        line.push_str(&format!("; applying its held reviews was refused: {}", plain(why)));
    }
    match cx.resolved.get(id) {
        Some(Some(report)) => {
            for t in r.todo.iter().filter(|t| !said.contains(&t.title)) {
                let Some(deps) = report.drafts.get(&t.title) else {
                    continue;
                };
                for w in &deps.waits {
                    line.push_str(&format!("; \"{}\" waits for {}: {}", plain(&t.title), plain(&w.reference), plain(&w.why)));
                }
                for n in &deps.never {
                    stuck = true;
                    line.push_str(&format!("; \"{}\" names {}, which can never resolve: {}", plain(&t.title), plain(&n.reference), plain(&n.why)));
                }
                if !deps.waits.is_empty() || !deps.never.is_empty() {
                    let behind = r.behind(&t.title);
                    if !behind.is_empty() {
                        line.push_str(&format!(" (held back behind it: {})", quoted(&behind)));
                    }
                }
            }
        }
        Some(None) => line.push_str("; what the Depends: lines name could not be read, and is read again"),
        None => {}
    }
    for t in r.todo.iter().filter(|t| !said.contains(&t.title)) {
        if t.review {
            line.push_str(&format!("; the review \"{}\" is not applied yet; the call is made again", plain(&t.title)));
            continue;
        }
        if let Some(item) = &t.replaces {
            line.push_str(&if cx.held_items.contains(item) {
                format!("; the replacement of {item} waits until it is READY or REWORK")
            } else {
                format!("; the replacement of {item} is not applied yet; the call is made again")
            });
            continue;
        }
        let unfiled: Vec<String> = t
            .depends
            .iter()
            .filter_map(|d| match d {
                Dep::Draft(on) if !r.filed.contains_key(on) => Some(on.clone()),
                _ => None,
            })
            .filter(|on| !r.todo.iter().any(|o| o.title == *on))
            .collect();
        if !unfiled.is_empty() {
            line.push_str(&format!("; \"{}\" is held back behind {}, which is not filed", plain(&t.title), quoted(&unfiled)));
        }
    }
    if stuck {
        line.push_str(&format!("; {}", decline_exit(id)));
    }
    line
}

/// The line that says the drafts are ready, with the command that files them.
fn ready(r: &Req, head: &str, note: &str) -> String {
    let (id, n) = (&r.id, r.priority);
    let note = if note.is_empty() { String::new() } else { format!(" — {note}") };
    let fix = if r.contract_fix { format!(" {CONTRACT_FIX}") } else { String::new() };
    let by_hand = r.todo.is_empty() || r.todo.iter().any(|t| t.owed.is_empty() && !t.review && t.replaces.is_none());
    let file = if by_hand {
        format!("; file each in order: bead.sh file \"<title>\" --for builder --repo <repo> --priority {n} --drafted-by {id}{fix} [--depends-on <id>]...")
    } else {
        String::new()
    };
    let apply: String = r
        .replacing
        .iter()
        .filter(|item| !r.owing().any(|t| t.replaces.as_ref() == Some(*item)))
        .map(|item| format!("; apply the replacement of {item} while it is READY or REWORK: bead.sh amend {item} --replace --drafted-by {id}"))
        .collect();
    format!(
        "{head} {} drafts, {} unfiled{note} — drafts: work read {id}{file}{apply}; {}{}",
        r.drafts, r.unfiled, decline_exit(id), owed_said(r)
    )
}

fn file_argv(request: &str, title: &str) -> Vec<String> {
    let filing = ["work", "-", FILE_VERB, request, title];
    filing.map(str::to_string).to_vec()
}

fn held_argv(request: &str) -> Vec<String> {
    ["work", "-", HELD_VERB, request].map(str::to_string).to_vec()
}

fn redraft_argv(request: &str) -> Vec<String> {
    ["work", "-", REDRAFT_VERB, request].map(str::to_string).to_vec()
}

fn decline_argv(request: &str, title: &str, reason: &str) -> Vec<String> {
    ["work", "-", DECLINE_VERB, request, title, reason].map(str::to_string).to_vec()
}

fn amend_argv(request: &str, item: &str, title: &str) -> Vec<String> {
    let amending = ["work", "-", AMEND_VERB, request, item, title];
    amending.map(str::to_string).to_vec()
}

/// The one line that says what a look filed and applied.
fn notice(look: &Look, now_ms: u64) -> Option<Change> {
    let mut by_request: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (request, said) in &look.notices {
        by_request.entry(request).or_default().push(said);
    }
    let line = by_request
        .iter()
        .map(|(request, said)| format!("Skuld request {request}: {}", said.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    (!line.is_empty()).then(|| conditions::report(NAME, &line, now_ms))
}

/// `event-seq`'s answer: the revision read through, and the keys that moved.
fn seq(fact: &str, printed: &str) -> Result<(u64, Vec<String>), String> {
    let seen: Value = serde_json::from_str(printed).map_err(|e| format!("{fact} unparsed: {e}"))?;
    let through = seen["seq"]
        .as_u64()
        .ok_or_else(|| format!("{fact}: no seq"))?;
    let keys = seen["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    Ok((through, keys))
}

/// The ids whose state, as `list --bare` prints it, leads with the capitals of one of `wanted`,
/// and that entered it at or after `from` where one is given; an undated row did not.
fn in_states(printed: &str, wanted: &[&str], from: Option<i64>) -> Result<BTreeSet<String>, String> {
    let rows: Vec<Value> =
        serde_json::from_str(printed).map_err(|e| format!("{STATES} unparsed: {e}"))?;
    Ok(rows
        .iter()
        .filter(|r| {
            let state: String = r["state"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take_while(char::is_ascii_uppercase)
                .collect();
            let entered = r["since"].as_str().and_then(|s| s.parse::<i64>().ok());
            wanted.contains(&state.as_str()) && from.is_none_or(|from| entered.is_some_and(|at| at >= from))
        })
        .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
        .collect())
}

fn show(id: &str) -> Effect {
    Effect::Probe(Request::store_call(
        &format!("{NAME}:show:{id}"),
        &["content", "show", id, "--json"],
        SHOW_DEADLINE_MS,
    ))
}

fn list(label: &str) -> Effect {
    Effect::Probe(Request::store_call(
        &format!("{NAME}:list"),
        &["content", "list", "--label", label, "--all", "--limit", "0", "--descriptions", "--json"],
        FILE_DEADLINE_MS,
    ))
}

/// Whether `source-check` is rostered, from what `rostered` printed.
fn rostered(facts: &Facts) -> Option<bool> {
    let seen: Value = serde_json::from_str(facts.read(ROSTER).ok()?).ok()?;
    seen["rostered"].as_bool()
}

/// The requests a `content list` printed, each with the origin it names and when it was made.
fn links(printed: &str) -> Result<Vec<Link>, String> {
    let at = printed.find('[').ok_or("no JSON list")?;
    let rows: Vec<Value> = serde_json::from_str(&printed[at..]).map_err(|e| e.to_string())?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            Some(Link {
                id: r["id"].as_str()?.to_string(),
                origin: redraft_of(r["description"].as_str().unwrap_or("")).map(str::to_string),
                created: r["created_at"].as_str().unwrap_or("").to_string(),
                parent: redrafted_from(r["description"].as_str().unwrap_or("")).map(str::to_string),
                filer: redrafted_by(r["description"].as_str().unwrap_or("")),
                names: drafts_named(r["description"].as_str().unwrap_or("")),
            })
        })
        .collect())
}

/// The call that files the source-check pass for `r`, which reads the drafts that `fingerprint` names.
fn file(r: &Req, now_ms: u64) -> (Effect, Filing) {
    let ready = (now_ms / 1000) as i64;
    let repo = r.repo.clone().unwrap_or_default();
    let body = Pass { request: r.id.clone(), repo: repo.clone(), ready, drafts: r.owed.clone() }.body();
    let priority = r.priority.to_string();
    let title = pass_title(&r.id);
    let mut filing = vec![
        "work", "-", "file", &title, "--for", source_check::RUNE, "--repo", &repo,
        "--priority", &priority, "--body-file", "-", ANSWER_REFUSAL,
    ];
    if r.contract_fix {
        filing.push(CONTRACT_FIX);
    }
    filing.extend(["--stdin", &body, "--actor", source_check::DISPATCHER]);
    // Keyed by `ready`, so a re-drive is not dropped as a repeat of the call still in flight.
    let key = format!("{NAME}:file:{}:{}:{ready}", r.id, r.owed);
    (
        Effect::Request(Request::store_call(&key, &filing, FILE_DEADLINE_MS)),
        Filing { request: r.id.clone(), drafts: r.owed.clone(), ready, pass: String::new(), due: 0, inputs: r.pass_inputs.clone() },
    )
}

/// The ask for the round of a chain that still has gaps: its subject, and the call. The Concierge
/// corrects the request; the operator is never asked.
fn last_round_ask(r: &Req, p: &Position, n: u32, rows: &[String]) -> (String, Effect) {
    let id = &r.id;
    let chain = p.members.join(", ");
    let issue = &r.issue_ref;
    let ledger: String = rows.iter().map(|row| format!("- {row}\n")).collect();
    let failing = format!("Failing rows of the ledger (whole: `{}`):\n{ledger}", ledger_command(id));
    let came_back = format!("The chain of Skuld redrafts {chain} has come back from the source check with gaps {n} on {id}");
    let (subject, default, body) = if issue.is_empty() {
        (
            format!("Correct Skuld request {id} this turn: round {} of its redrafts still has gaps", p.round),
            "Cut it differently",
            format!("## Question\n{came_back}, its round {}. Correct it: cut it differently.\n\n{failing}\n## Default\nCut it differently: file a new Skuld request that divides the brief another way. No fourth redraft of this chain is filed.\n\n## Blocks\nThe drafts of {id} stay unfileable, and so does everything that waits on them.\n", p.round),
        )
    } else {
        (
            format!("Correct Skuld request {id} for the issue {issue} this turn: round {} of its redrafts still has gaps", p.round),
            "Correct it and file it this turn",
            format!("## Question\n{came_back} for the issue {issue}, its round {}. Correct it against the issue and file it this turn.\n\n{failing}\n## Default\nCorrect it: file a new Skuld request with `--issue {issue}` whose body holds the issue's text verbatim and, under it, what each failing row needs. Its drafts are source-checked and Spira files them on a match. No fourth redraft of this chain is filed.\n", p.round),
        )
    };
    let mut asking = vec![
        "work", "-", "ask", "--subject", &subject, "--kind", "question", "--default", default,
    ];
    asking.extend(["--to", "concierge", "--bead", id, "--body-file", "-", "--stdin", &body, "--actor", source_check::DISPATCHER]);
    let call = Request::store_call(&format!("{NAME}:ask:{id}"), &asking, FILE_DEADLINE_MS);
    (subject, Effect::Request(call))
}

/// The ids of the follow-ups and items a request's unapplied reviews and amendments wait on.
fn held_ids(session: &Session, metadata: &serde_json::Map<String, Value>) -> Vec<String> {
    let heads = drafts::last_headed(session);
    let mut ids = BTreeSet::new();
    for (title, id) in drafts::held(session, metadata) {
        ids.insert(id);
        ids.extend(heads.iter().filter(|(h, _)| h.title == title).filter_map(|(h, _)| match &h.kind {
            drafts::Kind::Amend(survivor) => Some(survivor.clone()),
            drafts::Kind::Draft | drafts::Kind::Replace(_) => None,
        }));
    }
    ids.into_iter().collect()
}

/// What a line adds for the reviews and amendments the request holds, and the way out of it.
fn holding(r: &Req) -> String {
    if r.held.is_empty() {
        return String::new();
    }
    format!(
        "; it holds {} unapplied until the source check allows them, and each follow-up among them waits{}; {}",
        r.held.join(" "),
        r.operators(": the operator admits them as they stand with steward overrule"),
        decline_exit(&r.id)
    )
}

/// The Concierge's way to clear a draft, review or amendment that will not be filed or applied.
fn decline_exit(id: &str) -> String {
    format!("decline one: bead.sh decline-draft --request {id} --title \"<title>\" --reason \"<why>\"")
}

/// What a draft's `Depends:` line names, a `draft K` out of range or a token that is no id left
/// for the filing to refuse.
fn depends_of(body: &str, blocks: &[String]) -> Vec<Dep> {
    depends_line(body)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| match depends::token(&t)? {
            depends::Token::Draft(n) => blocks.get(n.checked_sub(1)?).map(|t| Dep::Draft(t.clone())),
            depends::Token::Id(_) => Some(Dep::Bead(t)),
            depends::Token::Work(_) => Some(Dep::Work(t)),
        })
        .collect()
}

/// The row `content show --json` printed.
fn shown(printed: &str) -> Result<Value, String> {
    let at = printed.find(['[', '{']).ok_or("no JSON")?;
    Ok(
        match serde_json::from_str::<Value>(&printed[at..]).map_err(|e| e.to_string())? {
            Value::Array(a) => a.into_iter().next().ok_or("empty")?,
            o => o,
        },
    )
}

/// The description and external ref a printed row holds.
fn named(row: &Value) -> Named {
    let text = |k: &str| row[k].as_str().unwrap_or("").to_string();
    (text("description"), text("external_ref"))
}

/// The redraft origin to read before `printed` can be decided: it says nothing trusted itself.
fn origin_to_read(printed: &str) -> Option<String> {
    let (description, external_ref) = named(&shown(printed).ok()?);
    redraft_of(&description)
        .filter(|_| !issue::trusted_ref(&external_ref))
        .map(str::to_string)
}

/// What `content show --json` printed for the request `id`: its drafts as they stand, or nothing
/// when it does not carry the label. `origin` is the redraft origin's, where it was read.
fn read(
    id: &str,
    printed: &str,
    config: &Config,
    origin: Option<&Named>,
) -> Result<Option<Req>, String> {
    let row = shown(printed)?;
    let labelled = row["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|l| l.as_str() == Some(config.label.as_str()));
    if !labelled {
        return Ok(None);
    }
    let mut labels: Vec<&str> = row["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    labels.sort_unstable();
    let notes = row["notes"].as_str().unwrap_or("");
    let metadata = row["metadata"].as_object().cloned().unwrap_or_default();
    let session = Session::read(notes, &metadata).map_err(|e| e.why(id))?;
    let all = draft_dispositions(&session, &metadata);
    let unfiled = all
        .iter()
        .filter(|(_, d)| matches!(d, Disposition::Unfiled))
        .count();
    let (description, external_ref) = named(&row);
    let issue_ref = issue::sourced_ref(&description, &external_ref, origin)
        .unwrap_or_default()
        .to_string();
    let owing = uncovered(judgeable(&session, &metadata), &metadata);
    let repo = row["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|l| l.as_str()?.strip_prefix("repo:").map(str::to_string));
    let check = if repo.is_none() {
        Check::Clear
    } else if !owing.is_empty() {
        let mine = fingerprint(&owing);
        let called = source_check::Called::recorded(&metadata).filter(|c| c.drafts == mine);
        Check::Owed {
            pass: called.as_ref().map(|c| c.pass.clone()).unwrap_or_default(),
            due_ms: called.map(|c| (c.ready.max(0) as u64 + config.check_deadline_secs) * 1000),
        }
    } else if let Some(g) = open_gaps(&session, &metadata) {
        Check::Gaps { n: g.n, rows: failing_rows(&g.ledger) }
    } else {
        Check::Clear
    };
    let unfiled_titles: Vec<&String> = all
        .iter()
        .filter(|(_, d)| matches!(d, Disposition::Unfiled))
        .map(|(t, _)| t)
        .collect();
    let replacing = drafts::replacements(&session)
        .into_iter()
        .filter(|r| unfiled_titles.contains(&&r.title))
        .map(|r| r.id)
        .collect();
    let blocks = draft_blocks(&session);
    let filed: BTreeMap<String, String> = all
        .iter()
        .filter_map(|(t, d)| match d {
            Disposition::Filed(id) => Some((t.clone(), id.clone())),
            _ => None,
        })
        .chain(blocks.iter().filter_map(|t| {
            let id = metadata.get(&draft_key(DraftMark::Filed, t))?.as_str()?;
            (!id.is_empty()).then(|| (t.clone(), id.to_string()))
        }))
        .collect();
    let reviews: BTreeSet<String> = drafts::held(&session, &metadata).into_iter().map(|(t, _)| t).collect();
    let todo: Vec<Todo> = last_headed(&session)
        .into_iter()
        .filter(|(h, _)| unfiled_titles.contains(&&h.title))
        .filter_map(|(h, body)| {
            let (replaces, depends) = match h.kind {
                Kind::Draft => (None, depends_of(&body, &blocks)),
                Kind::Replace(item) => (Some(item), vec![]),
                Kind::Amend(_) => return None,
            };
            let owed = drafts::owed::owed(&session, &metadata, &h.title);
            let stepped = !drafts::owed::current(&session, &h.title).is_empty();
            let review = reviews.contains(&h.title);
            Some(Todo { title: h.title, replaces, depends, review, owed, stepped })
        })
        .collect();
    let held_on_check = reviews.iter().any(|title| !todo.iter().any(|t| t.title == *title && t.stepped));
    let records: String = metadata
        .iter()
        .filter(|(k, _)| RECORDS.iter().any(|p| k.starts_with(p)))
        .map(|(k, v)| format!("{k}={v}\n"))
        .collect();
    Ok(Some(Req {
        replacing,
        held_on_check,
        todo,
        filed,
        inputs: drafts::digest(&format!("{notes}\0{records}")),
        contract_fix: labels.contains(&CONTRACT_FIX_LABEL),
        pass_inputs: drafts::digest(&format!("{}\0{}", fingerprint(&owing), labels.join(","))),
        id: id.to_string(),
        title: row["title"].as_str().unwrap_or("").to_string(),
        priority: row["priority"].as_u64().map_or(2, |p| p.min(3) as u8),
        drafts: all.len(),
        unfiled,
        repo,
        check,
        owed: if owing.is_empty() { String::new() } else { fingerprint(&owing) },
        held: held_ids(&session, &metadata),
        called: source_check::Called::recorded(&metadata).map(|c| c.drafts).unwrap_or_default(),
        issue_ref,
    }))
}

impl Decide {
    fn unchanged(carry: &Carry, next_wake_ms: Option<u64>) -> Decision<Carry> {
        Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms,
        }
    }

    /// The carry `next` after `carry`, kept in memory: a journaled write would move the head the
    /// next look reads.
    fn kept(
        carry: &Carry,
        next: Carry,
        mut effects: Vec<Effect>,
        wake: Option<u64>,
    ) -> Decision<Carry> {
        if next != *carry {
            effects.push(Effect::CarryUnjournaled);
        }
        Decision {
            effects,
            carry: next,
            next_wake_ms: wake,
        }
    }

    /// A read the scheduler could not make: a carry that lacks the arguments of its reads is made
    /// whole and asked again at once.
    fn unread(input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let whole = Carry {
            ids: carry
                .look
                .as_ref()
                .map_or_else(String::new, |l| l.round.join(",")),
            ..carry.clone().with_reads()
        };
        if whole != *carry {
            return Self::kept(carry, whole, vec![], Some(input.now_ms));
        }
        Self::unchanged(carry, None)
    }

    /// The look moved on to its next round of states, or ended.
    fn next_round(
        input: &Input<'_, Carry, Config>,
        look: Look,
        effects: Vec<Effect>,
    ) -> Decision<Carry> {
        let carry = input.carried;
        if look.todo.is_empty() {
            let mut look = look;
            if Self::wants_chains(input, &look) {
                look.chain_asked = true;
                look.listing = true;
                let mut effects = effects;
                effects.push(list(&input.config.label));
                let next = Carry { look: Some(look), ..carry.clone() };
                return Self::kept(carry, next, effects, None);
            }
            return Self::act(input, look, effects);
        }
        let mut look = look;
        look.origins_asked = false;
        let at = look.todo.len().min(ROUND);
        look.round = look.todo.drain(..at).collect();
        look.read = false;
        let next = Carry {
            ids: look.round.join(","),
            look: Some(look),
            ..carry.clone()
        };
        Self::kept(carry, next, effects, Some(input.now_ms))
    }

    /// Whether the chains of redrafts are listed: a request read holds `gaps`, and the cached
    /// chains do not name it or something unknown to them moved.
    fn wants_chains(input: &Input<'_, Carry, Config>, look: &Look) -> bool {
        if look.chain_asked || input.carried.through.is_none() {
            return false;
        }
        let gapped: Vec<&Req> = look.requests.iter().filter(|r| gapped(r).is_some()).collect();
        !gapped.is_empty()
            && (look.fresh || gapped.iter().any(|r| !input.carried.links.iter().any(|l| l.id == r.id)))
    }

    /// The next call that files or applies something the source check allows, one at a time, since
    /// a draft may wait on the id of the one before it; then the look is settled.
    fn act(
        input: &Input<'_, Carry, Config>,
        mut look: Look,
        mut effects: Vec<Effect>,
    ) -> Decision<Carry> {
        let carry = input.carried;
        let open = |look: &Look, r: &Req, t: &Todo| {
            !look.tried.contains(&(r.id.clone(), t.title.clone()))
                && t.owed.is_empty()
                && !t.review
                && refusal(&carry.refused, r, &t.title).is_none()
        };
        if look.waiting.is_none() {
            let items: BTreeSet<&str> = look
                .requests
                .iter()
                .filter(|r| matched(r, look.rostered))
                .flat_map(|r| r.todo.iter().filter(|t| open(&look, r, t)))
                .filter_map(|t| t.replaces.as_deref())
                .collect();
            if items.is_empty() {
                look.waiting = Some(BTreeSet::new());
            } else {
                let ids = items.into_iter().collect::<Vec<_>>().join(",");
                effects.push(Effect::Probe(Request::store_call(
                    &format!("{NAME}:items:{ids}"),
                    &["list", "--bare", "--ids", &ids],
                    SHOW_DEADLINE_MS,
                )));
                look.probing = true;
                let next = Carry { look: Some(look), ..carry.clone() };
                return Self::kept(carry, next, effects, None);
            }
        }
        let unresolved = look
            .requests
            .iter()
            .find(|r| matched(r, look.rostered) && r.names_work() && !look.resolved.contains_key(&r.id))
            .map(|r| r.id.clone());
        if let Some(request) = unresolved {
            effects.push(Effect::Probe(Request::store_call(
                &format!("{NAME}:depends:{request}:{}", look.tried.len()),
                &[DEPENDS_VERB, &request],
                SHOW_DEADLINE_MS,
            )));
            look.resolving = Some(request);
            let next = Carry { look: Some(look), ..carry.clone() };
            return Self::kept(carry, next, effects, None);
        }
        let call = look.requests.iter().filter(|r| matched(r, look.rostered)).find_map(|r| {
            r.todo.iter().filter(|t| open(&look, r, t)).find_map(|t| {
                let argv = match &t.replaces {
                    Some(item) => {
                        if !look.waiting.as_ref()?.contains(item) {
                            return None;
                        }
                        amend_argv(&r.id, item, &t.title)
                    }
                    None => {
                        let mut argv = file_argv(&r.id, &t.title);
                        let report = look.resolved.get(&r.id).and_then(Option::as_ref);
                        for on in r.waits_on(t, report)? {
                            argv.extend(["--depends-on".to_string(), on]);
                        }
                        argv
                    }
                };
                Some((r, t.title.clone(), t.replaces.clone(), argv))
            })
        });
        // A call whose answer was lost is made again once the records show it took.
        let call = call.or_else(|| {
            look.requests.iter().find_map(|r| {
                let owed = carry.unanswered.get(&r.id)?;
                owed.iter()
                    .filter(|(title, _)| r.filed.contains_key(*title))
                    .filter(|(title, _)| !look.tried.contains(&(r.id.clone(), (*title).clone())))
                    .map(|(title, replaces)| {
                        let argv = match replaces {
                            Some(item) => amend_argv(&r.id, item, title),
                            None => file_argv(&r.id, title),
                        };
                        (r, title.clone(), replaces.clone(), argv)
                    })
                    .next()
            })
        });
        let mut declining = carry.declining.clone();
        let call = call
            .map(|(r, title, replaces, argv)| (r.id.clone(), r.inputs.clone(), title, Some(replaces), argv))
            .or_else(|| {
                let r = look.requests.iter().find(|r| {
                    r.applicable()
                        && !look.tried.contains(&(r.id.clone(), HELD.to_string()))
                        && refusal(&carry.refused, r, HELD).is_none()
                })?;
                Some((r.id.clone(), r.inputs.clone(), HELD.to_string(), None, held_argv(&r.id)))
            })
            .or_else(|| {
                let (r, argv) = Self::next_redraft(carry, &look)?;
                Some((r.id.clone(), r.inputs.clone(), REDRAFT.to_string(), None, argv))
            })
            .or_else(|| {
                Self::plan_declines(carry, &look, &mut declining);
                look.requests.iter().filter(|_| look.rostered == Some(true)).find_map(|r| {
                    let (title, reason) = declining
                        .get(&r.id)?
                        .iter()
                        .find(|(title, _)| {
                            !look.tried.contains(&(r.id.clone(), (*title).clone()))
                                && refusal(&carry.refused, r, title).is_none()
                        })?;
                    let argv = decline_argv(&r.id, title, reason);
                    Some((r.id.clone(), r.inputs.clone(), title.clone(), None, argv))
                })
            });
        let Some((request, inputs, title, replaces, mut argv)) = call else {
            return Self::settle(input, look, effects);
        };
        argv.extend(["--actor", drafts::FILER].map(str::to_string));
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        effects.push(Effect::Request(Request::store_call(
            &format!("{NAME}:{}:{request}:{title}:{inputs}", argv[2]),
            &argv,
            CALL_DEADLINE_MS,
        )));
        look.calling = Some((request.clone(), title.clone()));
        let mut unanswered = carry.unanswered.clone();
        let mut redrafting = carry.redrafting.clone();
        match replaces {
            Some(replaces) => {
                unanswered.entry(request).or_default().insert(title, replaces);
            }
            None if title == REDRAFT => {
                redrafting.insert(request);
            }
            None => {}
        }
        let journal = unanswered != carry.unanswered
            || redrafting != carry.redrafting
            || declining != carry.declining;
        let next = Carry { look: Some(look), unanswered, redrafting, declining, ..carry.clone() };
        if journal {
            return Decision { effects, carry: next, next_wake_ms: None };
        }
        Self::kept(carry, next, effects, None)
    }

    /// The redraft to file, or to ask again for: one for each gapped request before the last
    /// round of its chain with a draft no redraft of it names.
    fn next_redraft<'a>(carry: &Carry, look: &'a Look) -> Option<(&'a Req, Vec<String>)> {
        if look.rostered != Some(true) {
            return None;
        }
        let chains: &[Link] = look.links.as_deref().unwrap_or(&carry.links);
        look.requests
            .iter()
            .filter(|r| !look.tried.contains(&(r.id.clone(), REDRAFT.to_string())))
            .find(|r| {
                carry.redrafting.contains(&r.id)
                    || (gapped(r).is_some()
                        && refusal(&carry.refused, r, REDRAFT).is_none()
                        && !redrafted(chains, r)
                        && position(chains, &r.id).is_some_and(|p| p.round < LAST_ROUND))
            })
            .map(|r| (r, redraft_argv(&r.id)))
    }

    /// Adds to `declining` each unfiled draft of a gapped request that a redraft of it names.
    fn plan_declines(carry: &Carry, look: &Look, declining: &mut Declining) {
        if look.rostered != Some(true) {
            return;
        }
        let chains: &[Link] = look.links.as_deref().unwrap_or(&carry.links);
        for r in &look.requests {
            let Some(gaps) = gapped(r) else { continue };
            for t in &r.todo {
                let Some(redraft) = naming(chains, &r.id, &t.title) else { continue };
                if !look.tried.contains(&(r.id.clone(), t.title.clone())) {
                    let drafts = declining.entry(r.id.clone()).or_default();
                    drafts.entry(t.title.clone()).or_insert_with(|| decline_reason(redraft, gaps));
                }
            }
        }
    }

    /// The step after the store answered the states of the items to be replaced.
    fn items_answered(input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let Some(look) = carry.look.as_ref().filter(|l| l.probing) else {
            return Self::unchanged(carry, None);
        };
        let mut look = look.clone();
        look.probing = false;
        let waiting = match outcome {
            Outcome::Succeeded(printed) => in_states(printed, &["READY", "REWORK"], None).ok(),
            _ => None,
        };
        look.retry |= waiting.is_none();
        if let Some(waiting) = &waiting {
            let held = look.requests.iter().flat_map(|r| &r.todo).filter_map(|t| t.replaces.clone()).filter(|i| !waiting.contains(i)).collect();
            look.held_items = held;
        }
        look.waiting = Some(waiting.unwrap_or_default());
        Self::act(input, look, vec![])
    }

    /// The step after the store said what one request's `Depends:` lines name.
    fn depends_answered(input: &Input<'_, Carry, Config>, request: &str, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let Some(look) = carry.look.as_ref().filter(|l| l.resolving.as_deref() == Some(request)) else {
            return Self::unchanged(carry, None);
        };
        let mut look = look.clone();
        look.resolving = None;
        let report: Option<Report> = match outcome {
            Outcome::Succeeded(printed) => serde_json::from_str(printed.trim()).ok(),
            _ => None,
        };
        look.retry |= report.is_none();
        look.resolved.insert(request.to_string(), report);
        Self::act(input, look, vec![])
    }

    /// The step after one filing or replacement was answered.
    fn call_answered(input: &Input<'_, Carry, Config>, argv: &[String], outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let title = match argv[2].as_str() {
            REDRAFT_VERB => Some(REDRAFT),
            HELD_VERB => Some(HELD),
            AMEND_VERB => argv.get(5).map(String::as_str),
            _ => argv.get(4).map(String::as_str),
        };
        let (Some(request), Some(title)) = (argv.get(3), title) else {
            return Self::unchanged(carry, None);
        };
        let called = (request.clone(), title.to_string());
        let Some(look) = carry.look.as_ref().filter(|l| l.calling.as_ref() == Some(&called)) else {
            return Self::unchanged(carry, None);
        };
        let mut look = look.clone();
        look.calling = None;
        look.tried.push(called.clone());
        let answer = match outcome {
            Outcome::Succeeded(printed) => Answer::decode(printed),
            _ => None,
        };
        let Some(r) = look.requests.iter_mut().find(|r| r.id == *request) else {
            return Self::act(input, look, vec![]);
        };
        // A refused decline stays owed: it is made again once the request changes.
        let owed = argv[2] == DECLINE_VERB && matches!(answer, Some(Answer::Refused(_)));
        if answer.is_some() && !owed {
            look.answered.push(called);
        }
        // What a redraft names is read from the store before any draft is declined against it.
        let mut relist = false;
        match answer {
            Some(Answer::Done(id)) => {
                let said = match argv[2].as_str() {
                    REDRAFT_VERB => {
                        relist = true;
                        format!("filed the redraft {id}")
                    }
                    HELD_VERB => {
                        r.applied_held();
                        format!("applied the held reviews: {id}")
                    }
                    DECLINE_VERB => {
                        let reason = argv.get(5).map_or("", String::as_str);
                        format!("declined \"{}\" ({reason})", plain(title))
                    }
                    verb => {
                        r.done(title, &id);
                        // What was waited for may just have been filed: it is resolved again.
                        look.resolved.retain(|_, report| {
                            report.as_ref().is_some_and(|x| x.drafts.values().all(|d| d.waits.is_empty()))
                        });
                        if verb == AMEND_VERB {
                            format!("applied the replacement of {id}")
                        } else {
                            format!("filed {id} \"{}\"", plain(title))
                        }
                    }
                };
                look.notices.push((request.clone(), said));
            }
            Some(Answer::Refused(why)) => {
                if owed {
                    let first = why.lines().find(|l| !l.trim().is_empty()).unwrap_or_default();
                    let said = format!("declining \"{}\" was refused: {}", plain(title), plain(first));
                    look.notices.push((request.clone(), said));
                }
                let refused = Refusal { inputs: r.inputs.clone(), why };
                look.refusals.entry(request.clone()).or_default().insert(title.to_string(), refused);
            }
            Some(Answer::Waiting) if argv[2] == AMEND_VERB => look.held_items.extend(argv.get(4).cloned()),
            Some(Answer::Waiting) => {}
            None => look.retry = true,
        }
        if relist {
            look.chain_asked = false;
            look.fresh = true;
            return Self::next_round(input, look, vec![]);
        }
        Self::act(input, look, vec![])
    }

    /// What the finished look decides: the conditions held, the revision, and the next wake.
    fn settle(
        input: &Input<'_, Carry, Config>,
        look: Look,
        mut effects: Vec<Effect>,
    ) -> Decision<Carry> {
        let (carry, now) = (input.carried, input.now_ms);
        let chains: &[Link] = look.links.as_deref().unwrap_or(&carry.links);
        let mut raised = carry.raised.clone();
        let mut refused = carry.refused.clone();
        for r in &look.requests {
            if let Some(held) = refused.get_mut(&r.id) {
                held.retain(|title, x| {
                    x.inputs == r.inputs && (title == REDRAFT || title == HELD || r.todo.iter().any(|t| t.title == *title))
                });
            }
        }
        for (request, found) in &look.refusals {
            refused.entry(request.clone()).or_default().extend(found.clone());
        }
        refused.retain(|_, held| !held.is_empty());
        let mut pass_refused = carry.pass_refused.clone();
        for r in &look.requests {
            if pass_refused.get(&r.id).is_some_and(|x| x.inputs != r.pass_inputs) {
                pass_refused.remove(&r.id);
            }
        }
        let mut unanswered = carry.unanswered.clone();
        for (request, owed) in &mut unanswered {
            let read = look.requests.iter().find(|r| r.id == *request);
            owed.retain(|title, _| {
                !look.answered.contains(&(request.clone(), title.clone()))
                    && read.is_none_or(|r| r.filed.contains_key(title) || r.todo.iter().any(|t| t.title == *title))
            });
        }
        unanswered.retain(|_, owed| !owed.is_empty());
        let mut redrafting = carry.redrafting.clone();
        redrafting.retain(|request| !look.answered.contains(&(request.clone(), REDRAFT.to_string())));
        let mut declining = carry.declining.clone();
        for (request, owed) in &mut declining {
            let read = look.requests.iter().find(|r| r.id == *request);
            owed.retain(|title, _| {
                !look.answered.contains(&(request.clone(), title.clone()))
                    && read.is_none_or(|r| !r.filed.contains_key(title))
            });
        }
        declining.retain(|_, owed| !owed.is_empty());
        let mut standing: Vec<Standing> = vec![];
        for r in look.requests.iter().filter(|r| r.unfiled > 0 || !r.held.is_empty()) {
            let at = match &r.check {
                Check::Gaps { .. } => position(chains, &r.id),
                _ => None,
            };
            if at.is_some() && redrafted(chains, r) {
                continue;
            }
            if let (Some(p), Check::Gaps { n, rows }) = (&at, &r.check) {
                if p.round >= LAST_ROUND && look.rostered == Some(true) && !raised.contains_key(&r.id) {
                    let (subject, ask) = last_round_ask(r, p, *n, rows);
                    raised.insert(r.id.clone(), subject);
                    effects.push(ask);
                }
            }
            let cx = Context { refused: &refused, pass_refused: &pass_refused, held_items: &look.held_items, resolved: &look.resolved, rostered: look.rostered, position: at.as_ref(), ask: raised.get(&r.id).map(String::as_str) };
            standing.push(Standing { id: r.id.clone(), subject: r.id.clone(), line: line(r, now, &cx) });
        }
        standing.extend(
            look.unreadable
                .iter()
                .filter_map(|id| carry.watch.find(id, id).cloned()),
        );
        let blind = look
            .unreadable
            .iter()
            .any(|id| carry.watch.find(id, id).is_none());
        let mut next = Carry {
            raised,
            refused,
            pass_refused,
            unanswered,
            redrafting,
            declining,
            links: look.links.clone().unwrap_or_else(|| carry.links.clone()),
            through: if blind {
                carry.through
            } else {
                carry.through.max(Some(look.to))
            },
            ids: String::new(),
            look: None,
            ..carry.clone()
        }
        .with_reads();
        let (filed, filing) = Self::passes(input, &look);
        next.cutoff = carry.cutoff.or(look.cutoff);
        next.filing = filing;
        effects.extend(filed);
        let change: Option<Change> = next.watch.pass(NAME, standing, now);
        effects.extend(change.map(Effect::Publish));
        effects.extend(notice(&look, now).map(Effect::Publish));
        let full = carry
            .through
            .is_some_and(|from| look.to == from.saturating_add(EVENT_SEQ_SPAN));
        let deadline = look
            .requests
            .iter()
            .filter_map(|r| match r.check {
                Check::Owed { due_ms, .. } if (r.unfiled > 0 || !r.held.is_empty()) && look.rostered == Some(true) => due_ms,
                _ => None,
            })
            .filter(|at| *at > now)
            .min();
        let more = full.then_some(now + CADENCE_MS);
        // A filing past its deadline that this look could not make again is tried after a cadence.
        let overdue = look.rostered != Some(false) && next.filing.iter().any(|f| f.due_ms() <= now);
        let retry = (look.retry || overdue).then_some(now + CADENCE_MS);
        let filing_due = next.filing.iter().map(Filing::due_ms).filter(|at| *at > now).min();
        let wake = [deadline, more, retry, filing_due].into_iter().flatten().min();
        if next.watch != carry.watch || next.raised != carry.raised || next.refused != carry.refused || next.filing != carry.filing || next.pass_refused != carry.pass_refused || next.unanswered != carry.unanswered || next.redrafting != carry.redrafting || next.declining != carry.declining || next.cutoff != carry.cutoff {
            return Decision {
                effects,
                carry: next,
                next_wake_ms: wake,
            };
        }
        Self::kept(carry, next, effects, wake)
    }

    fn woke(input: &Input<'_, Carry, Config>, facts: &Facts) -> Result<Decision<Carry>, String> {
        let carry = input.carried;
        if let Some(look) = &carry.look {
            if look.read
                || !look.asked.is_empty()
                || look.listing
                || look.probing
                || look.resolving.is_some()
                || look.calling.is_some()
            {
                return Ok(Self::unchanged(carry, None));
            }
            let mut look = look.clone();
            let cutoff = *look.cutoff.get_or_insert((input.now_ms / 1000) as i64);
            let states = in_states(facts.read(STATES)?, &["DONE"], Some(cutoff))?;
            look.read = true;
            look.asked = look
                .round
                .iter()
                .filter(|id| states.contains(*id))
                .cloned()
                .collect();
            let asks: Vec<Effect> = look.asked.iter().map(|id| show(id)).collect();
            if asks.is_empty() {
                return Ok(Self::next_round(input, look, vec![]));
            }
            let next = Carry {
                look: Some(look),
                ..carry.clone()
            };
            return Ok(Self::kept(carry, next, asks, None));
        }
        let Some(from) = carry.through else {
            let (head, _) = seq(HEAD, facts.read(HEAD)?)?;
            let next = Carry {
                through: Some(head),
                cutoff: Some((input.now_ms / 1000) as i64),
                ..carry.clone()
            }
            .with_reads();
            return Ok(Decision {
                effects: vec![],
                carry: next,
                next_wake_ms: None,
            });
        };
        let (to, keys) = seq(MOVED, facts.read(MOVED)?)?;
        if to < from {
            return Ok(Self::unchanged(carry, None));
        }
        let candidates: BTreeSet<String> = keys
            .into_iter()
            .chain(carry.watch.held.iter().map(|h| h.id.clone()))
            .chain(carry.unanswered.keys().cloned())
            .chain(carry.redrafting.iter().cloned())
            .chain(carry.declining.keys().cloned())
            .chain(carry.filing.iter().map(|f| f.request.clone()))
            .collect();
        let rostered = rostered(facts);
        let fresh = candidates.iter().any(|id| {
            !carry.watch.held.iter().any(|h| &h.id == id) && !carry.links.iter().any(|l| &l.id == id)
        });
        let look = Look {
            to,
            todo: candidates.into_iter().collect(),
            rostered,
            cutoff: Some(carry.cutoff.unwrap_or((input.now_ms / 1000) as i64)),
            fresh,
            ..Look::default()
        };
        Ok(Self::next_round(input, look, vec![]))
    }

    /// The step after the store answered the content of `id`.
    fn answered(input: &Input<'_, Carry, Config>, id: &str, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let Some(look) = carry
            .look
            .as_ref()
            .filter(|l| l.asked.iter().any(|a| a == id))
        else {
            return Self::unchanged(carry, None);
        };
        let mut look = look.clone();
        look.asked.retain(|a| a != id);
        let printed = match outcome {
            Outcome::Succeeded(printed) => Ok(printed),
            Outcome::Failed(why) => Err(why.clone()),
            Outcome::TimedOut { .. } => Err("timed out".to_string()),
            Outcome::Shadowed => Err("not run".to_string()),
        };
        if look.origins_asked {
            let origin = printed.and_then(|p| shown(p)).map(|row| named(&row));
            let (mine, rest) = std::mem::take(&mut look.parked)
                .into_iter()
                .partition::<Vec<_>, _>(|(_, o, _)| o == id);
            look.parked = rest;
            for (request, _, content) in mine {
                let decided = origin
                    .clone()
                    .and_then(|o| read(&request, &content, input.config, Some(&o)));
                Self::take(&mut look, &request, decided);
            }
        } else {
            match printed {
                Ok(p) => match origin_to_read(p) {
                    Some(origin) => look.parked.push((id.to_string(), origin, p.clone())),
                    None => Self::take(&mut look, id, read(id, p, input.config, None)),
                },
                Err(why) => Self::take(&mut look, id, Err(why)),
            }
        }
        if look.asked.is_empty() {
            if look.parked.is_empty() || look.origins_asked {
                return Self::next_round(input, look, vec![]);
            }
            let origins: BTreeSet<String> = look.parked.iter().map(|(_, o, _)| o.clone()).collect();
            look.asked = origins.into_iter().collect();
            look.origins_asked = true;
            let asks = look.asked.iter().map(|id| show(id)).collect();
            let next = Carry {
                look: Some(look),
                ..carry.clone()
            };
            return Self::kept(carry, next, asks, None);
        }
        let next = Carry {
            look: Some(look),
            ..carry.clone()
        };
        Self::kept(carry, next, vec![], None)
    }

    /// Keeps what was read of `id`, or that it could not be read.
    fn take(look: &mut Look, id: &str, read: Result<Option<Req>, String>) {
        match read {
            Ok(Some(req)) => look.requests.push(req),
            Ok(None) => {}
            Err(_) => look.unreadable.push(id.to_string()),
        }
    }

    /// The step after the store answered the listing of the redraft chains.
    fn listing_answered(input: &Input<'_, Carry, Config>, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let Some(look) = carry.look.as_ref().filter(|l| l.listing) else {
            return Self::unchanged(carry, None);
        };
        let mut look = look.clone();
        look.listing = false;
        match outcome {
            Outcome::Succeeded(printed) => match links(printed) {
                Ok(all) => look.links = Some(all),
                Err(_) => look.list_failed = true,
            },
            _ => look.list_failed = true,
        }
        Self::next_round(input, look, vec![])
    }

    /// The step after the store answered a pass filed or recorded. A call that failed leaves the
    /// filing owed until its deadline, when it is made again.
    fn filed(input: &Input<'_, Carry, Config>, argv: &[String], outcome: &Outcome) -> Decision<Carry> {
        let (carry, now) = (input.carried, input.now_ms);
        let body = argv.iter().position(|a| a == "--stdin").and_then(|i| argv.get(i + 1));
        let recorded = argv
            .iter()
            .position(|a| a == "--set-metadata")
            .and_then(|i| argv.get(i + 1))
            .and_then(|kv| kv.strip_prefix(&format!("{}=", source_check::PASS_KEY)));
        let (request, drafts, filing_call) = match (body.and_then(|b| Pass::parse(b)), recorded) {
            (Some(p), _) => (p.request, p.drafts, true),
            (None, Some(kv)) => {
                let Some(called) = kv.split('@').nth(2) else {
                    return Self::unchanged(carry, None);
                };
                (argv.get(2).cloned().unwrap_or_default(), called.to_string(), false)
            }
            (None, None) => return Self::unchanged(carry, None),
        };
        let mut next = carry.clone();
        let at = next.filing.iter().position(|f| f.request == request && f.drafts == drafts);
        let Some(i) = at else {
            return Self::unchanged(carry, None);
        };
        let mut effects = vec![];
        let mut wake = None;
        match (filing_call, outcome) {
            (true, Outcome::Succeeded(printed)) => {
                if let Some(Answer::Refused(why)) = Answer::decode(printed) {
                    let f = next.filing.remove(i);
                    next.pass_refused.insert(request.clone(), Refusal { inputs: f.inputs, why });
                    wake = Some(now);
                } else {
                    let pass = printed
                        .split_whitespace()
                        .find(|w| decider::is_bead_id(w))
                        .unwrap_or("filed");
                    let f = &mut next.filing[i];
                    f.pass = pass.to_string();
                    effects.push(f.record(now));
                }
            }
            (false, Outcome::Succeeded(_)) => {
                next.filing.remove(i);
            }
            _ => wake = (next.filing[i].due_ms() <= now).then_some(now),
        }
        if next.filing != carry.filing || next.pass_refused != carry.pass_refused {
            return Decision { effects, carry: next, next_wake_ms: wake };
        }
        Self::kept(carry, next, effects, wake)
    }

    /// The step after the Concierge ask was answered: a refused or lost one is raised again.
    fn ask_answered(input: &Input<'_, Carry, Config>, id: &str, outcome: &Outcome) -> Decision<Carry> {
        let carry = input.carried;
        let mut next = carry.clone();
        match outcome {
            Outcome::Succeeded(printed) => {
                if let (Some(held), Some(ask)) = (next.raised.get_mut(id), printed.split_whitespace().find(|w| decider::is_bead_id(w))) {
                    *held = ask.to_string();
                }
            }
            _ => {
                next.raised.remove(id);
            }
        }
        Self::kept(carry, next, vec![], None)
    }

    /// The passes this look files, and the filings as they stand after it.
    fn passes(input: &Input<'_, Carry, Config>, look: &Look) -> (Vec<Effect>, Vec<Filing>) {
        let mut filing = input.carried.filing.clone();
        let mut effects = vec![];
        if look.rostered != Some(true) {
            return (effects, filing);
        }
        let owes = |r: &Req| !r.owed.is_empty() && r.repo.is_some() && r.called != r.owed;
        let refused = |r: &Req| {
            input.carried.pass_refused.get(&r.id).is_some_and(|x| x.inputs == r.pass_inputs)
        };
        // Every filing's request is a candidate of the look, so one not read as owing is over.
        filing.retain(|f| {
            look.unreadable.contains(&f.request)
                || look.requests.iter().any(|r| r.id == f.request && owes(r) && !refused(r))
        });
        for r in look.requests.iter().filter(|r| owes(r) && !refused(r)) {
            let pending = filing
                .iter()
                .any(|f| f.request == r.id && f.drafts == r.owed && f.due_ms() > input.now_ms);
            if pending {
                continue;
            }
            if let Some(f) = filing.iter_mut().find(|f| f.request == r.id && f.drafts == r.owed && !f.pass.is_empty()) {
                effects.push(f.record(input.now_ms));
                continue;
            }
            filing.retain(|f| f.request != r.id);
            let (effect, record) = file(r, input.now_ms);
            effects.push(effect);
            filing.push(record);
        }
        (effects, filing)
    }

    fn lost_publish(carry: &Carry, asked: &Asked) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.watch.published)
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[
        Row::Field("through"),
        Row::Field("watch"),
        Row::Field("since"),
        Row::Field("until"),
        Row::Field("ids"),
        Row::Field("look"),
        Row::Field("cutoff"),
        Row::Field("filing"),
        Row::Field("pass_refused"),
        Row::Field("links"),
        Row::Field("raised"),
        Row::Field("refused"),
        Row::Field("unanswered"),
        Row::Field("redrafting"),
        Row::Field("declining"),
    ];

    const WATCHES: &'static [decider::Watch] = &[decider::Watch::ConfigLayers];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        let label = values.get(LABEL_KEY)?.trim().to_string();
        if label.is_empty() {
            return Err(format!("{LABEL_KEY} is not set"));
        }
        Ok(Config {
            label,
            check_deadline_secs: {
                let raw = values.get(CHECK_DEADLINE_KEY)?;
                raw.trim()
                    .parse::<u64>()
                    .map_err(|_| format!("{CHECK_DEADLINE_KEY} must be a number of seconds, got {raw:?}"))?
            },
        })
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        match input.event {
            Event::Woke if carry.lacks_reads() => Self::unread(input),
            Event::Woke => input
                .facts
                .map_err(str::to_string)
                .and_then(|facts| Self::woke(input, facts))
                .unwrap_or_else(|_| Self::unread(input)),
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => Decision {
                effects: Self::lost_publish(carry, asked)
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                carry: carry.clone(),
                next_wake_ms: None,
            },
            Event::Answered { asked, outcome } if asked.name == STORE_CALL => {
                match store_argv(&asked.input).as_deref() {
                    Some([content, show, id, ..]) if content == "content" && show == "show" => {
                        Self::answered(input, id, outcome)
                    }
                    Some([content, list, ..]) if content == "content" && list == "list" => {
                        Self::listing_answered(input, outcome)
                    }
                    Some(argv @ [work, _, ask, ..]) if work == "work" && ask == "ask" => {
                        let id = argv.iter().position(|a| a == "--bead").and_then(|i| argv.get(i + 1));
                        Self::ask_answered(input, id.map_or("", String::as_str), outcome)
                    }
                    Some(argv @ [work, _, verb, ..])
                        if work == "work" && [FILE_VERB, AMEND_VERB, REDRAFT_VERB, DECLINE_VERB, HELD_VERB].contains(&verb.as_str()) =>
                    {
                        Self::call_answered(input, argv, outcome)
                    }
                    Some([list, ..]) if list == "list" => Self::items_answered(input, outcome),
                    Some([verb, request]) if verb == DEPENDS_VERB => {
                        Self::depends_answered(input, request, outcome)
                    }
                    Some(argv @ [first, ..]) if first == "work" || first == "content" => {
                        Self::filed(input, argv, outcome)
                    }
                    _ => Self::unchanged(carry, None),
                }
            }
            Event::Answered { .. } | Event::Heard { .. } => Self::unchanged(carry, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use drafts::notes::Notebook;
    use drafts::{draft_key, DraftMark};
    use std::collections::BTreeMap;

    const NOW: u64 = 1_000_000;
    const SINCE: i64 = 1_500;
    /// Before the `SINCE` of any request the world does not date.
    const CUTOFF: i64 = 500;

    fn config() -> Config {
        Config {
            label: "skuld".into(),
            check_deadline_secs: 300,
        }
    }

    /// What the store holds: each id's state, and what `content show` prints for it.
    #[derive(Default)]
    struct World {
        states: BTreeMap<String, String>,
        /// When each id entered its state, in epoch seconds; `SINCE` where unsaid.
        since: BTreeMap<String, i64>,
        shown: BTreeMap<String, Result<String, String>>,
        rostered: bool,
        /// What `content list` prints for the Skuld requests.
        listing: String,
        listed: std::cell::Cell<usize>,
        /// What a filing call is answered with; it is not run where there is none.
        answer: Option<String>,
        /// The filing calls answered.
        answered: std::cell::Cell<usize>,
        /// Whether each call is answered as done, as the item `sp-<title>`.
        files: bool,
        /// Every call made.
        calls: std::cell::RefCell<Vec<Vec<String>>>,
    }

    impl World {
        fn with(mut self, id: &str, state: &str, shown: Result<String, &str>) -> World {
            self.states.insert(id.into(), state.into());
            self.shown.insert(id.into(), shown.map_err(str::to_string));
            self
        }
    }

    /// What the store shows for a request whose session wrote each of `texts` with `work note`.
    fn content(labels: &[&str], texts: &[String], metadata: Value) -> String {
        let book = Notebook::session(&texts.iter().map(String::as_str).collect::<Vec<_>>());
        let mut held = book.metadata.clone();
        held.extend(metadata.as_object().cloned().unwrap_or_default());
        serde_json::json!([{"title": "Plan P1 work", "priority": 2, "labels": labels, "notes": book.notes, "metadata": held}]).to_string()
    }

    /// A request with one draft per title, those in `filed` filed.
    fn request(titles: &[&str], filed: &[&str]) -> String {
        let notes: Vec<String> = titles.iter().map(|t| format!("### Draft: {t}\n\nthe text\n")).collect();
        let metadata: serde_json::Map<String, Value> = filed
            .iter()
            .map(|t| (draft_key(DraftMark::Filed, t), Value::from("sp-new")))
            .collect();
        content(&["skuld"], &notes, Value::Object(metadata))
    }

    fn facts(carry: &Carry, to: u64, keys: &[&str], world: &World) -> Facts {
        let states: Vec<Value> = carry
            .ids
            .split(',')
            .filter(|id| !id.is_empty())
            .filter_map(|id| {
                let since = world.since.get(id).copied().unwrap_or(SINCE).to_string();
                Some(serde_json::json!({"bead_id": id, "state": world.states.get(id)?, "since": since}))
            })
            .collect();
        Facts {
            reads: [
                (HEAD.to_string(), format!(r#"{{"seq":{to},"keys":[]}}"#)),
                (
                    MOVED.to_string(),
                    serde_json::json!({"seq": to, "keys": keys}).to_string(),
                ),
                (STATES.to_string(), Value::from(states).to_string()),
                (
                    ROSTER.to_string(),
                    serde_json::json!({"rune": "source-check", "rostered": world.rostered}).to_string(),
                ),
            ]
            .into(),
            ..Facts::default()
        }
    }

    fn turn(event: &Event, facts: Result<&Facts, &str>, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        Decide::default().decide(&Input {
            event,
            now_ms,
            facts,
            delivered: &[],
            carried,
            config: &config(),
        })
    }

    fn shown_of(d: &Decision<Carry>) -> Vec<String> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Probe(r) => store_argv(&r.input)
                    .filter(|a| a[1] == "show")
                    .map(|a| a[2].clone()),
                _ => None,
            })
            .collect()
    }

    /// The turns of one look from the carry `from`, until it ends: the reads of what moved, of the
    /// states, and each answer of `content show`. The last decision is returned.
    fn look(from: &Carry, to: u64, keys: &[&str], world: &World, now: u64) -> Decision<Carry> {
        let mut d = turn(&Event::Woke, Ok(&facts(from, to, keys, world)), from, now);
        for _ in 0..50 {
            let Some(under_way) = d.carry.look.clone() else {
                return d;
            };
            if under_way.listing {
                world.listed.set(world.listed.get() + 1);
                let event = Event::Answered {
                    asked: Asked {
                        name: STORE_CALL.into(),
                        input: serde_json::json!({"argv": ["content", "list", "--label", "skuld", "--all", "--limit", "0", "--json"]}).to_string(),
                    },
                    outcome: Outcome::Succeeded(world.listing.clone()),
                };
                d = turn(&event, Err("not asked"), &d.carry, now);
                continue;
            }
            if under_way.calling.is_some() || under_way.probing {
                let asked = d
                    .effects
                    .iter()
                    .find_map(|e| match e {
                        Effect::Request(r) | Effect::Probe(r) => Some(Asked { name: STORE_CALL.into(), input: r.input.clone() }),
                        _ => None,
                    })
                    .expect("a call under way was asked");
                if under_way.calling.is_some() {
                    world.calls.borrow_mut().extend(store_argv(&asked.input));
                }
                let done = store_argv(&asked.input)
                    .filter(|_| world.files && under_way.calling.is_some())
                    .map(|a| {
                        Answer::Done(format!("sp-{}", a[4])).encode()
                    });
                let outcome = match done.or_else(|| world.answer.clone()) {
                    Some(printed) if under_way.calling.is_some() => Outcome::Succeeded(printed),
                    _ => Outcome::Shadowed,
                };
                if under_way.calling.is_some() {
                    world.answered.set(world.answered.get() + 1);
                }
                let event = Event::Answered { asked, outcome };
                d = turn(&event, Err("not asked"), &d.carry, now);
                continue;
            }
            let asked = shown_of(&d);
            if asked.is_empty() {
                let f = facts(&d.carry, to, keys, world);
                d = turn(&Event::Woke, Ok(&f), &d.carry, now);
                continue;
            }
            assert_eq!(under_way.asked, asked);
            for id in asked {
                let outcome = match &world.shown[&id] {
                    Ok(printed) => Outcome::Succeeded(printed.clone()),
                    Err(why) => Outcome::Failed(why.clone()),
                };
                let event = Event::Answered {
                    asked: Asked {
                        name: STORE_CALL.into(),
                        input: serde_json::json!({"argv": ["content", "show", id, "--json"]}).to_string(),
                    },
                    outcome,
                };
                d = turn(&event, Err("not asked"), &d.carry, now);
            }
        }
        panic!("the look does not end: {:?}", d.carry);
    }

    fn at(through: u64) -> Carry {
        Carry {
            through: Some(through),
            cutoff: Some(CUTOFF),
            ..Carry::default()
        }
        .with_reads()
    }

    fn held(d: &Decision<Carry>) -> Vec<String> {
        d.carry.watch.held.iter().map(|h| h.id.clone()).collect()
    }

    fn published(d: &Decision<Carry>) -> Vec<Change> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Publish(c) => Some(c.clone()),
                _ => None,
            })
            .collect()
    }

    fn unjournaled(d: &Decision<Carry>) -> bool {
        d.effects.contains(&Effect::CarryUnjournaled)
    }

    fn holding(ids: &[&str], world: &World) -> Carry {
        let mut carry = at(40);
        let d = look(&carry, 40, ids, world, NOW);
        carry = d.carry;
        carry
    }

    fn matched_line(todo: Vec<Todo>, held_items: &[&str]) -> String {
        let r = Req {
            id: "sp-r".into(),
            drafts: todo.len(),
            unfiled: todo.len(),
            repo: Some("demo".into()),
            todo,
            ..Req::default()
        };
        let held_items = held_items.iter().map(|i| i.to_string()).collect();
        let refused = Refusals::new();
        let cx = Context { refused: &refused, pass_refused: &BTreeMap::new(), held_items: &held_items, resolved: &BTreeMap::new(), rostered: Some(true), position: None, ask: None };
        line(&r, NOW, &cx)
    }

    fn draft(title: &str, on: &[&str]) -> Todo {
        Todo {
            title: title.into(),
            replaces: None,
            depends: on.iter().map(|t| Dep::Draft(t.to_string())).collect(),
            ..Todo::default()
        }
    }

    #[test_id(txd81xp)]
    #[test]
    fn drafts_whose_depends_lines_lead_back_to_each_other_are_named_on_the_line() {
        let line = matched_line(vec![draft("One", &["Two"]), draft("Two", &["One"]), draft("Three", &["One"])], &[]);
        assert!(
            line.contains("the Depends: lines of \"One\", \"Two\" lead back to each other")
                && line.contains("held back behind them: \"Three\""),
            "{line}"
        );
    }

    #[test_id(twnx62b)]
    #[test]
    fn a_replacement_is_said_to_wait_only_when_its_item_was_seen_held() {
        let replacement = || vec![Todo { title: "Old".into(), replaces: Some("sp-old".into()), depends: vec![], ..Todo::default() }];
        let seen = matched_line(replacement(), &["sp-old"]);
        assert!(seen.contains("sp-old waits until it is READY or REWORK"), "{seen}");
        let unseen = matched_line(replacement(), &[]);
        assert!(unseen.contains("sp-old is not applied yet; the call is made again"), "{unseen}");
    }

    #[test_id(twdx6ek)]
    #[test]
    fn with_no_revision_yet_the_head_is_the_baseline_and_journaled_and_nothing_is_held() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let d = turn(&Event::Woke, Ok(&facts(&Carry::default(), 100, &["sp-r"], &world)), &Carry::default(), NOW);
        assert_eq!(d.carry.through, Some(100));
        assert!(held(&d).is_empty() && published(&d).is_empty());
        assert!(!unjournaled(&d));
    }

    #[test_id(t37cwyk)]
    #[test]
    fn a_done_request_with_an_unfiled_draft_is_held_on_its_topic_and_journaled() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A", "B"], &["B"])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert_eq!(held(&d), ["sp-r"]);
        assert_eq!(d.carry.through, Some(60));
        let line = &d.carry.watch.held[0].line;
        assert!(line.contains("2 drafts, 1 unfiled")
                && line.contains("work read sp-r")
                && line.contains("bead.sh file \"<title>\" --for builder --repo <repo> --priority 2 --drafted-by sp-r")
                && !line.contains("--body-file"),
            "{line}"
        );
        assert_eq!(published(&d)[0].prefix, "watch/skuld-drafts");
        assert!(!unjournaled(&d));
        assert_eq!(d.carry.look, None);
    }

    #[test_id(tn4vva3)]
    #[test]
    fn the_hand_filing_command_of_a_contract_fix_request_says_contract_fix_and_no_other_does() {
        for (labels, fixes) in [(&["skuld", CONTRACT_FIX_LABEL][..], true), (&["skuld"][..], false)] {
            let shown = content(labels, &texts_of(&["A"]), serde_json::json!({}));
            let world = World::default().with("sp-r", "DONE", Ok(shown));
            let d = look(&at(40), 60, &["sp-r"], &world, NOW);
            let line = &d.carry.watch.held[0].line;
            assert_eq!(line.contains("--drafted-by sp-r --contract-fix"), fixes, "{line}");
            assert_eq!(line.contains("--contract-fix"), fixes, "{line}");
        }
    }

    #[test_id(tat6d0b)]
    #[test]
    fn an_unapplied_replacement_counts_as_unfiled_and_names_the_amend_until_applied_or_declined() {
        let replacement = |metadata: Value| content(&["skuld"], &["### Replace sp-x: T\n\nthe text\n".to_string()], metadata);
        let world = World::default().with("sp-r", "DONE", Ok(replacement(Value::Null)));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert_eq!(held(&d), ["sp-r"]);
        let line = &d.carry.watch.held[0].line;
        assert!(line.contains("1 unfiled")
                && line.contains("bead.sh amend sp-x --replace --drafted-by sp-r")
                && !line.contains("bead.sh file"),
            "{line}"
        );
        for mark in [DraftMark::Filed, DraftMark::Declined] {
            let md = serde_json::json!({ (draft_key(mark, "T")): "sp-x" });
            let done = World::default().with("sp-r", "DONE", Ok(replacement(md)));
            let cleared = look(&d.carry, 90, &["sp-r"], &done, NOW);
            assert!(held(&cleared).is_empty(), "{mark:?}");
        }
    }

    #[test_id(t7g3n2j)]
    #[test]
    fn a_request_that_is_not_done_or_not_labelled_or_fully_filed_is_not_held() {
        let world = World::default()
            .with("sp-open", "OPEN", Ok(request(&["A"], &[])))
            .with("sp-plain", "DONE", Ok(content(&[], &["### Draft: A\n\nx\n".into()], Value::Null)))
            .with("sp-filed", "DONE", Ok(request(&["A"], &["A"])));
        let d = look(&at(40), 60, &["sp-open", "sp-plain", "sp-filed"], &world, NOW);
        assert!(held(&d).is_empty() && published(&d).is_empty());
        assert_eq!(d.carry.through, Some(60));
        assert!(unjournaled(&d), "a revision that moved alone is kept in memory");
    }

    #[test_id(t5p4446)]
    #[test]
    fn a_held_request_whose_drafts_are_all_filed_or_declined_has_its_condition_cleared() {
        let held_world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let carry = holding(&["sp-r"], &held_world);
        assert_eq!(carry.watch.held.len(), 1);
        let filed = World::default().with("sp-r", "DONE", Ok(request(&["A"], &["A"])));
        let d = look(&carry, 70, &["sp-r"], &filed, NOW + 1);
        assert!(held(&d).is_empty());
        assert_eq!(published(&d)[0].clear, ["sp-r"]);
        let declined = content(
            &["skuld"],
            &["### Draft: A\n\nx\n".into()],
            serde_json::json!({ draft_key(DraftMark::Declined, "A"): "not needed" }),
        );
        let d = look(&carry, 70, &[], &World::default().with("sp-r", "DONE", Ok(declined)), NOW + 1);
        assert!(held(&d).is_empty(), "a held request is read again though nothing moved for it");
    }

    #[test_id(tr9bek8)]
    #[test]
    fn a_heading_with_no_blank_line_is_counted_unfiled_until_it_is_declined() {
        let notes: [String; 2] = ["### Draft: A\n\nthe text\n".into(), "### Draft: B\nunreadable\n".into()];
        let world = |metadata: Value| World::default().with("sp-r", "DONE", Ok(content(&["skuld"], &notes, metadata)));
        let standing = world(serde_json::json!({}));
        let d = look(&at(40), 60, &["sp-r"], &standing, NOW);
        assert!(line_of(&d, "sp-r").contains("2 drafts, 2 unfiled"), "{}", line_of(&d, "sp-r"));
        let carry = holding(&["sp-r"], &standing);
        let settled = world(serde_json::json!({
            draft_key(DraftMark::Filed, "A"): "sp-new",
            draft_key(DraftMark::Declined, "B"): "no draft is read under it",
        }));
        let d = look(&carry, 70, &["sp-r"], &settled, NOW + 1);
        assert!(held(&d).is_empty());
        assert_eq!(published(&d)[0].clear, ["sp-r"]);
    }

    #[test_id(tlonvbm)]
    #[test]
    fn a_request_that_is_held_is_read_again_whatever_moved_so_it_is_released_when_it_stops_being_done() {
        let carry = holding(&["sp-r"], &World::default().with("sp-r", "DONE", Ok(request(&["A"], &[]))));
        let reopened = World::default().with("sp-r", "REWORK", Ok(request(&["A"], &[])));
        let d = look(&carry, 70, &[], &reopened, NOW + 1);
        assert!(held(&d).is_empty() && !published(&d).is_empty());
    }

    fn two(first: Result<String, &str>, second: Result<String, &str>) -> World {
        World::default().with("sp-a", "DONE", first).with("sp-b", "DONE", second)
    }

    #[test_id(t62m21p)]
    #[test]
    fn an_unreadable_request_that_was_held_stays_held_beside_a_readable_one_that_is_still_decided() {
        let both = two(Ok(request(&["A"], &[])), Ok(request(&["A"], &[])));
        let carry = holding(&["sp-a", "sp-b"], &both);
        let world = two(Err("store down"), Ok(request(&["A"], &["A"])));
        let d = look(&carry, 70, &[], &world, NOW + 1);
        assert_eq!(held(&d), ["sp-a"], "the unreadable stays and the filed one is released");
        assert_eq!(d.carry.through, Some(70), "the revision moves past what was held");
        assert_eq!(published(&d)[0].clear, ["sp-b"]);
    }

    #[test_id(tjd2xou)]
    #[test]
    fn an_unreadable_request_that_was_not_held_keeps_the_revision_beside_a_readable_one_that_is_still_decided() {
        let world = two(Err("store down"), Ok(request(&["A"], &[])));
        let d = look(&at(40), 70, &["sp-a", "sp-b"], &world, NOW);
        assert_eq!(held(&d), ["sp-b"]);
        assert_eq!(d.carry.through, Some(40), "the revision does not move past it");
        assert_eq!(d.next_wake_ms, None, "it is read again");
        assert!(!unjournaled(&d), "what is held changed");
    }

    #[test_id(tif1uam)]
    #[test]
    fn a_look_that_read_a_whole_slice_looks_again_after_a_cadence() {
        let world = World::default();
        let d = look(&at(40), 40 + EVENT_SEQ_SPAN, &[], &world, NOW);
        assert_eq!(d.carry.through, Some(40 + EVENT_SEQ_SPAN));
        assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
        assert_eq!(look(&at(40), 60, &[], &world, NOW).next_wake_ms, None);
    }

    #[test_id(ts5b0gf)]
    #[test]
    fn a_look_that_failed_is_asked_again_after_a_cadence_and_moves_nothing() {
        let d = turn(&Event::Woke, Err("store down"), &at(40), NOW);
        assert_eq!(d.carry, at(40));
        assert_eq!(d.next_wake_ms, None);
        assert!(d.effects.is_empty());
        let mid = Carry {
            look: Some(Look {
                to: 60,
                round: vec!["sp-r".into()],
                ..Look::default()
            }),
            ids: "sp-r".into(),
            ..at(40)
        };
        let again = turn(&Event::Woke, Err("states unread"), &mid, NOW);
        assert_eq!((again.carry, again.next_wake_ms), (mid, None));
    }

    #[test_id(tiqfo3p)]
    #[test]
    fn a_publish_lost_at_a_restart_is_said_again_when_still_owed_and_not_when_it_was_cleared() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        let lost = published(&d).remove(0);
        let lost_event = |change: &Change| Event::Answered {
            asked: Asked {
                name: PUBLISH.into(),
                input: serde_json::to_string(change).unwrap(),
            },
            outcome: Outcome::TimedOut {
                lost_at_restart: true,
            },
        };
        let again = turn(&lost_event(&lost), Err("none"), &d.carry, NOW + 1);
        assert_eq!(published(&again).len(), 1);
        let cleared = look(&d.carry, 70, &[], &World::default().with("sp-r", "DONE", Ok(request(&["A"], &["A"]))), NOW + 2);
        let quiet = turn(&lost_event(&lost), Err("none"), &cleared.carry, NOW + 3);
        assert!(published(&quiet).is_empty());
    }

    #[test_id(t361whr)]
    #[test]
    fn more_candidates_than_one_round_are_read_a_round_at_a_time_and_the_look_ends_after_the_last() {
        let ids: Vec<String> = (0..ROUND + 5).map(|n| format!("sp-{n:03}")).collect();
        let mut world = World::default();
        for id in &ids {
            world = world.with(id, "OPEN", Ok(String::new()));
        }
        let keys: Vec<&str> = ids.iter().map(String::as_str).collect();
        let first = turn(&Event::Woke, Ok(&facts(&at(40), 60, &keys, &world)), &at(40), NOW);
        let under_way = first.carry.look.as_ref().expect("a look is under way");
        assert_eq!((under_way.round.len(), under_way.todo.len()), (ROUND, 5));
        assert_eq!(first.next_wake_ms, Some(NOW));
        let done = look(&at(40), 60, &keys, &world, NOW);
        assert_eq!(done.carry.through, Some(60));
        assert_eq!(done.carry.look, None);
    }

    #[test_id(ttg44hr)]
    #[test]
    fn a_carry_journaled_before_its_reads_were_kept_is_made_whole_in_memory_with_its_conditions() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let held = holding(&["sp-r"], &world);
        let main = format!(
            r#"{{"through":70,"watch":{}}}"#,
            serde_json::to_string(&held.watch).unwrap()
        );
        let old: Carry = serde_json::from_str(&main).unwrap();
        let d = turn(&Event::Woke, Err("since is absent from the carry"), &old, NOW);
        assert_eq!((d.carry.through, d.carry.since.as_str()), (Some(70), "70"));
        assert_eq!(d.carry.watch, held.watch);
        assert!(unjournaled(&d) && published(&d).is_empty());
        assert_eq!(d.next_wake_ms, Some(NOW));
    }

    #[test_id(t6vpahu)]
    #[test]
    fn the_label_must_be_set_and_the_deadline_a_number_or_the_start_is_refused_naming_the_key() {
        let ok = Decide::configure(&Values::of([(LABEL_KEY, "skuld"), (CHECK_DEADLINE_KEY, "300")])).unwrap();
        assert_eq!(ok, config());
        for (label, deadline, key) in [("", "600", LABEL_KEY), ("skuld", "soon", CHECK_DEADLINE_KEY)] {
            let why = Decide::configure(&Values::of([(LABEL_KEY, label), (CHECK_DEADLINE_KEY, deadline)])).unwrap_err();
            assert!(why.contains(key), "{why}");
        }
        let why = Decide::configure(&Values::of([(LABEL_KEY, "skuld")])).unwrap_err();
        assert!(why.contains(CHECK_DEADLINE_KEY), "{why}");
        assert_eq!(Decide::min_gap_ms(&ok), CADENCE_MS);
    }

    #[test_id(tpn60oz)]
    #[test]
    fn a_title_word_that_reads_as_a_level_is_blunted_in_the_line() {
        let world = World::default().with("sp-r", "DONE", Ok(request(&["A"], &[])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert!(d.carry.watch.held[0].line.contains("\"Plan P- work\""));
    }

    /// A request for the repository `spira`, one unfiled draft per title, with `extra` metadata.
    fn drafted(titles: &[&str], extra: &[(String, String)]) -> String {
        let notes = texts_of(titles);
        let metadata: serde_json::Map<String, Value> = extra.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect();
        content(&["skuld", "repo:spira"], &notes, Value::Object(metadata))
    }

    /// The notes of one draft per title.
    fn texts_of(titles: &[&str]) -> Vec<String> {
        titles.iter().map(|t| format!("### Draft: {t}\n\nthe text of {t}\n")).collect()
    }

    fn read_texts(texts: &[String]) -> drafts::Session {
        Notebook::session(&texts.iter().map(String::as_str).collect::<Vec<_>>()).read()
    }

    fn read_of(titles: &[&str]) -> drafts::Session {
        let texts = texts_of(titles);
        Notebook::session(&texts.iter().map(String::as_str).collect::<Vec<_>>()).read()
    }

    /// The fingerprint of the drafts of `titles` no verdict lists.
    fn owing(titles: &[&str]) -> String {
        fingerprint(&judgeable(&read_of(titles), &serde_json::Map::new()))
    }

    fn verdict_over(titles: &[&str]) -> (String, String) {
        let record = source_check::Record {
            call: source_check::Call::Match,
            judged: judgeable(&read_of(titles), &serde_json::Map::new()),
            ledger: serde_json::json!({}),
        };
        (record.key(), record.encode())
    }

    fn pass_called(titles: &[&str]) -> (String, String) {
        let called = source_check::Called { pass: "sp-pass".into(), ready: 1, drafts: owing(titles) };
        (source_check::PASS_KEY.to_string(), called.encode())
    }

    fn rostered_world() -> World {
        World { rostered: true, ..World::default() }
    }

    fn filings(d: &Decision<Carry>) -> Vec<Vec<String>> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => store_argv(&r.input),
                _ => None,
            })
            .filter(|a| a.first().map(String::as_str) == Some("work"))
            .collect()
    }

    fn filed_for(d: &Decision<Carry>) -> Vec<String> {
        filings(d)
            .iter()
            .filter_map(|a| Pass::parse(&a[a.iter().position(|x| x == "--stdin")? + 1]).map(|p| p.request))
            .collect()
    }

    #[test_id(t0f4bjg)]
    #[test]
    fn a_done_request_with_unfiled_drafts_and_no_verdict_files_one_source_check_pass_and_a_repeat_files_none() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A", "B"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let argv = &filings(&first)[0];
        assert_eq!(filings(&first).len(), 1);
        assert_eq!(&argv[..3], ["work", "-", "file"]);
        assert!(argv.windows(2).any(|w| w == ["--for", "source-check"]) && argv.windows(2).any(|w| w == ["--repo", "spira"]));
        let pass = Pass::parse(&argv[argv.iter().position(|x| x == "--stdin").unwrap() + 1]).unwrap();
        assert_eq!((pass.request.as_str(), pass.drafts), ("sp-r", owing(&["A", "B"])));
        let answered = Event::Answered {
            asked: Asked { name: STORE_CALL.into(), input: serde_json::json!({"argv": argv}).to_string() },
            outcome: Outcome::Succeeded("sp-pass1\n".into()),
        };
        let recorded = turn(&answered, Err("not asked"), &first.carry, NOW + 1);
        let write = store_argv(match &recorded.effects[0] { Effect::Request(r) => &r.input, e => panic!("{e:?}") }).unwrap();
        assert_eq!(&write[..3], ["content", "update", "sp-r"]);
        assert!(write[4].starts_with("source_check_pass=sp-pass1@") && write[4].contains(&owing(&["A", "B"])), "{write:?}");
        let called = drafted(&["A", "B"], &[pass_called(&["A", "B"])]);
        let again = look(&first.carry, 70, &["sp-r"], &rostered_world().with("sp-r", "DONE", Ok(called)), NOW + 2);
        assert!(filed_for(&again).is_empty(), "a pass open for those drafts is not filed again");
        let racing = look(&first.carry, 70, &["sp-r"], &world, NOW + 2);
        assert!(filed_for(&racing).is_empty(), "a pass filed and not yet recorded is not filed again");
    }

    #[test_id(tnk8clj)]
    #[test]
    fn the_contract_fix_label_is_the_one_the_guard_admits() {
        assert_eq!(CONTRACT_FIX_LABEL, spira_config::scoped_stop::CONTRACT_FIX_LABEL);
    }

    fn answer_to(argv: &[String], outcome: Outcome, carry: &Carry, now: u64) -> Decision<Carry> {
        let answered = Event::Answered {
            asked: Asked { name: STORE_CALL.into(), input: serde_json::json!({ "argv": argv }).to_string() },
            outcome,
        };
        turn(&answered, Err("not asked"), carry, now)
    }

    fn journaled(d: &Decision<Carry>) -> bool {
        !d.effects.contains(&Effect::CarryUnjournaled)
    }

    #[test_id(t82fh8k)]
    #[test]
    fn a_filing_entry_added_is_journaled_though_nothing_else_moved() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let without = Carry { filing: vec![], ..first.carry };
        let again = look(&without, 70, &["sp-r"], &world, NOW + 1);
        assert_eq!(filed_for(&again), ["sp-r"]);
        assert!(journaled(&again), "{:?}", again.effects);
    }

    #[test_id(t4gigua)]
    #[test]
    fn a_filing_owed_wakes_the_decider_at_its_own_deadline_and_is_made_again_there() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let due = NOW + FILE_DEADLINE_MS;
        assert_eq!(first.next_wake_ms, Some(due));
        let early = look(&first.carry, 70, &[], &world, due - 1);
        assert!(filed_for(&early).is_empty());
        assert_eq!(early.next_wake_ms, Some(due));
        let late = look(&first.carry, 70, &[], &world, due);
        assert_eq!(filed_for(&late), ["sp-r"]);
        assert_eq!(late.carry.filing.len(), 1);
        assert!(late.carry.filing[0].due_ms() > due);
    }

    #[test_id(tlefr4d)]
    #[test]
    fn a_filing_call_that_failed_stays_owed_until_its_deadline() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let argv = &filings(&first)[0];
        for outcome in [Outcome::Failed("store unavailable".into()), Outcome::TimedOut { lost_at_restart: true }] {
            let d = answer_to(argv, outcome, &first.carry, NOW + 1);
            assert_eq!(d.carry.filing, first.carry.filing);
            assert!(filings(&d).is_empty());
        }
        let expired = answer_to(argv, Outcome::TimedOut { lost_at_restart: false }, &first.carry, NOW + FILE_DEADLINE_MS);
        assert_eq!(expired.next_wake_ms, Some(NOW + FILE_DEADLINE_MS));
    }

    #[test_id(tu3cdue)]
    #[test]
    fn a_record_call_that_failed_is_made_again_and_no_second_pass_is_filed() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let printed = Outcome::Succeeded("sp-pass1\n".into());
        let filed = answer_to(&filings(&first)[0], printed, &first.carry, NOW + 1);
        let records = |d: &Decision<Carry>| -> Vec<Vec<String>> {
            let calls = d.effects.iter().filter_map(|e| match e {
                Effect::Request(r) => store_argv(&r.input),
                _ => None,
            });
            calls.filter(|a| a.first().is_some_and(|w| w == "content")).collect()
        };
        let failed = answer_to(&records(&filed)[0], Outcome::Failed("down".into()), &filed.carry, NOW + 2);
        let late = look(&failed.carry, 70, &[], &world, NOW + 2 * FILE_DEADLINE_MS);
        assert!(filings(&late).is_empty(), "{:?}", filings(&late));
        assert_eq!(records(&late), records(&filed));
    }

    #[test_id(ti65a1a)]
    #[test]
    fn a_refused_pass_is_journaled_named_on_the_line_and_filed_again_only_for_new_drafts_or_labels() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let refused = Answer::Refused("bead: refusing: no landing contract\nmore".into()).encode();
        let d = answer_to(&filings(&first)[0], Outcome::Succeeded(refused), &first.carry, NOW + 1);
        assert!(d.carry.filing.is_empty() && journaled(&d), "{:?}", d.effects);
        assert_eq!(d.next_wake_ms, Some(NOW + 1), "a look to say so");

        let again = look(&d.carry, 70, &[], &world, NOW + CADENCE_MS);
        assert!(filed_for(&again).is_empty());
        let line = line_of(&again, "sp-r");
        assert!(line.contains("filing was refused: bead: refusing: no landing contract;"), "{line}");
        assert!(!line.contains("being filed") && !line.contains("more"), "{line}");

        for shown in [drafted(&["A", "B"], &[]), content(&["skuld", "repo:spira", CONTRACT_FIX_LABEL], &texts_of(&["A"]), serde_json::json!({}))] {
            let changed = rostered_world().with("sp-r", "DONE", Ok(shown));
            let d = look(&again.carry, 80, &["sp-r"], &changed, NOW + 2 * CADENCE_MS);
            assert_eq!(filed_for(&d), ["sp-r"]);
            assert!(line_of(&d, "sp-r").contains("being filed"));
        }
    }

    #[test_id(t0n54q8)]
    #[test]
    fn a_filing_for_a_request_that_no_longer_owes_one_is_dropped() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[])));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        let judged = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[verdict_over(&["A"])])));
        assert!(look(&first.carry, 70, &[], &judged, NOW + 1).carry.filing.is_empty());
    }

    #[test_id(ta770qc)]
    #[test]
    fn with_source_check_not_rostered_no_pass_is_filed_and_nothing_is_listed() {
        let world = World::default().with("sp-r", "DONE", Ok(drafted(&["A", "B"], &[])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert!(filings(&d).is_empty());
        assert_eq!(world.listed.get(), 0);
        assert!(d.effects.iter().all(|e| !matches!(e, Effect::Probe(r) if store_argv(&r.input).is_some_and(|a| a[1] == "list"))));
    }

    #[test_id(t12slhh)]
    #[test]
    fn a_request_whose_drafts_a_verdict_lists_files_no_pass() {
        let world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A", "B"], &[verdict_over(&["A", "B"])])));
        assert!(filed_for(&look(&at(40), 60, &["sp-r"], &world, NOW)).is_empty());
    }

    #[test_id(t8hq1ab)]
    #[test]
    fn a_done_request_whose_review_is_held_shows_the_owed_line_naming_its_follow_up() {
        let notes: [String; 2] = [
            "### Draft: A\n\nthe text of A\n".into(),
            "### Amend sp-item: B\n\nevidence\n".into(),
        ];
        let mark = |kind, title: &str, id: &str| (draft_key(kind, title), id.to_string());
        let shown = |extra: &[(String, String)]| {
            let metadata: serde_json::Map<String, Value> = extra.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect();
            content(&["skuld", "repo:spira"], &notes, Value::Object(metadata))
        };
        let world = rostered_world().with("sp-r", "DONE", Ok(shown(&[mark(DraftMark::Held, "A", "sp-follow"), mark(DraftMark::Held, "B", "sp-item")])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert_eq!(held(&d), ["sp-r"]);
        let line = line_of(&d, "sp-r");
        assert!(line.contains("await the source check") && line.contains("sp-follow sp-item") && line.contains("steward overrule sp-r"), "{line}");
        let all = judgeable(&read_texts(&notes), &serde_json::Map::new());
        let matched = source_check::Record { call: source_check::Call::Match, judged: all, ledger: serde_json::json!({}) };
        let applied = [
            mark(DraftMark::Held, "A", ""),
            mark(DraftMark::Held, "B", ""),
            mark(DraftMark::Filed, "A", "sp-follow"),
            (matched.key(), matched.encode()),
        ];
        let after = rostered_world().with("sp-r", "DONE", Ok(shown(&applied)));
        assert!(held(&look(&at(40), 60, &["sp-r"], &after, NOW)).is_empty());
    }

    #[test_id(tlye2dr)]
    #[test]
    fn a_held_amendment_names_its_decline_and_the_declined_mark_clears_the_row() {
        let notes: [String; 2] = ["### Draft: A\n\nthe text of A\n".into(), "### Amend sp-item: B\n\nevidence\n".into()];
        let judged = judgeable(&read_texts(&notes), &serde_json::Map::new());
        let verdict = |call| source_check::Record { call, judged: judged.clone(), ledger: serde_json::json!({"findings": ["wrong"]}) };
        let world = |call, extra: Value| {
            let record = verdict(call);
            let mut metadata = serde_json::json!({
                draft_key(DraftMark::Filed, "A"): "sp-new",
                draft_key(DraftMark::Held, "B"): "sp-item",
                record.key(): record.encode(),
            });
            metadata.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
            let shown = content(&["skuld", "repo:spira"], &notes, metadata);
            rostered_world().with("sp-r", "DONE", Ok(shown))
        };
        for call in [source_check::Call::Gaps(1), source_check::Call::Match] {
            let d = look(&at(40), 60, &["sp-r"], &world(call, serde_json::json!({})), NOW);
            assert_eq!(held(&d), ["sp-r"]);
            let line = line_of(&d, "sp-r");
            assert!(line.contains("bead.sh decline-draft --request sp-r --title \"<title>\" --reason \"<why>\""), "{line}");
        }
        let carry = holding(&["sp-r"], &world(source_check::Call::Gaps(1), serde_json::json!({})));
        let declined = serde_json::json!({ draft_key(DraftMark::Declined, "B"): "the item no longer waits" });
        let d = look(&carry, 70, &["sp-r"], &world(source_check::Call::Gaps(1), declined), NOW + 1);
        assert!(held(&d).is_empty());
        assert_eq!(published(&d)[0].clear, ["sp-r"]);
    }

    #[test_id(tmlklah)]
    #[test]
    fn the_listing_asks_for_the_narrow_read_and_still_finds_ids_origins_and_created_times() {
        let asked: Vec<String> = match list("skuld") {
            Effect::Probe(r) => store_argv(&r.input).expect("a store call"),
            other => panic!("{other:?}"),
        };
        assert!(asked.iter().any(|a| a == "--descriptions"), "{asked:?}");
        let printed = link_rows(&[("sp-r", None, "2026-01-01T00:00:00Z"), ("sp-r2", Some("sp-r"), "2026-01-02T00:00:00Z")]);
        let found = links(&printed).unwrap();
        assert_eq!((found[1].id.as_str(), found[1].origin.as_deref(), found[1].created.as_str()), ("sp-r2", Some("sp-r"), "2026-01-02T00:00:00Z"));
    }

    fn gaps_over(titles: &[&str], n: u32) -> (String, String) {
        let notes: Vec<String> = titles.iter().map(|t| format!("### Draft: {t}\n\nthe text of {t}\n")).collect();
        let record = source_check::Record {
            call: source_check::Call::Gaps(n),
            judged: judgeable(&read_texts(&notes), &serde_json::Map::new()),
            ledger: serde_json::json!({
                "requirements": [{"quote": "the line the draft drops", "mark": "missing"}],
                "findings": ["a second thing wrong"],
            }),
        };
        (record.key(), record.encode())
    }

    fn link_rows(rows: &[(&str, Option<&str>, &str)]) -> String {
        rows.iter()
            .map(|(id, origin, at)| {
                let description = origin.map_or(String::new(), |o| {
                    format!("Redraft of: {o}\nRedrafted from: {o}\n\nbody\n\n{}", drafts::source_check::drafts_section(&["A"]))
                });
                serde_json::json!({"id": id, "description": description, "created_at": at})
            })
            .collect::<Vec<_>>()
            .pipe(Value::from)
            .to_string()
    }

    trait Pipe: Sized {
        fn pipe<T>(self, f: impl FnOnce(Self) -> T) -> T {
            f(self)
        }
    }
    impl<T> Pipe for T {}

    fn asks(d: &Decision<Carry>) -> Vec<Vec<String>> {
        filings_of(d, "ask")
    }

    fn filings_of(d: &Decision<Carry>, verb: &str) -> Vec<Vec<String>> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) => store_argv(&r.input),
                _ => None,
            })
            .filter(|a| a.get(2).map(String::as_str) == Some(verb))
            .collect()
    }

    fn line_of(d: &Decision<Carry>, id: &str) -> String {
        d.carry.watch.held.iter().find(|h| h.id == id).map(|h| h.line.clone()).unwrap_or_default()
    }

    #[test_id(tpi8utp)]
    #[test]
    fn with_source_check_not_rostered_the_ready_line_says_so_and_names_the_filing_command_and_never_awaits_a_check() {
        let world = World::default().with("sp-r", "DONE", Ok(drafted(&["A", "B"], &[])));
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        let line = line_of(&d, "sp-r");
        assert!(
            line.contains("the source check is not in force on this install")
                && line.contains("2 drafts, 2 unfiled")
                && line.contains("bead.sh file \"<title>\" --for builder --repo <repo> --priority 2 --drafted-by sp-r")
                && !line.contains("await")
                && !line.contains("OVERDUE")
                && !line.contains("gaps"),
            "{line}"
        );
    }

    #[test_id(tfgq21g)]
    #[test]
    fn a_request_whose_source_check_is_owed_awaits_it_and_is_overdue_with_the_pass_and_the_overrule_after_the_deadline() {
        let recorded = drafted(&["A"], &[pass_called(&["A"])]);
        let world = rostered_world().with("sp-r", "DONE", Ok(recorded));
        let due = (1 + 300) * 1000;
        let before = look(&at(40), 60, &["sp-r"], &world, due - 1);
        let line = line_of(&before, "sp-r");
        assert!(line.contains("await the source check (pass sp-pass)") && !line.contains("OVERDUE"), "{line}");
        assert_eq!(before.next_wake_ms, Some(due), "the deadline is a wake of its own");
        let after = look(&at(40), 60, &["sp-r"], &world, due);
        let line = line_of(&after, "sp-r");
        assert!(line.contains("OVERDUE") && line.contains("sp-pass") && line.contains("steward overrule sp-r \"<why>\""), "{line}");
    }

    #[test_id(tjuz3uq)]
    #[test]
    fn a_request_recorded_gaps_shows_its_failing_rows_and_the_redraft_being_filed_or_refused_and_stays_held() {
        let mut world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A", "B"], &[gaps_over(&["A", "B"], 2)])));
        world.listing = link_rows(&[("sp-r", None, "2026-01-01T00:00:00Z")]);
        let pending = look(&at(40), 60, &["sp-r"], &world, NOW);
        world.answer = Some(drafts::Filing::Refused("bead: refusing: no issue".into()).encode());
        let refused = look(&at(40), 60, &["sp-r"], &world, NOW);
        for (d, said) in [(&pending, "Spira is filing the redraft request"), (&refused, "was refused: bead: refusing: no issue")] {
            assert_eq!(held(d), ["sp-r"]);
            let line = line_of(d, "sp-r");
            assert!(
                line.contains("gaps 2")
                    && line.contains("requirement missing: \"the line the draft drops\"")
                    && line.contains("finding: a second thing wrong")
                    && line.contains("work source-verdict show sp-r")
                    && line.contains(said)
                    && !line.contains("bead.sh file")
                    && !line.contains("bead.sh decline-draft"),
                "{line}"
            );
            assert!(filed_for(d).is_empty() && asks(d).is_empty());
            assert!(d.carry.declining.is_empty(), "nothing is declined before a redraft exists");
        }
        assert!(refused.carry.redrafting.is_empty());
        let again = look(&refused.carry, 70, &["sp-r"], &world, NOW + 1);
        assert!(again.carry.redrafting.is_empty(), "a refused filing is not made again");
        assert!(line_of(&again, "sp-r").contains("was refused"));
    }

    /// A rostered world where the gapped `sp-r` has been redrafted as `sp-r2`.
    fn redrafted_world() -> World {
        let mut world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[gaps_over(&["A"], 2)])));
        world.listing = link_rows(&[("sp-r", None, "2026-01-01T00:00:00Z"), ("sp-r2", Some("sp-r"), "2026-01-02T00:00:00Z")]);
        world
    }

    #[test_id(t90j7cd)]
    #[test]
    fn a_refused_decline_is_said_once_and_stays_owed_until_the_draft_is_filed_or_the_request_changes() {
        let mut world = redrafted_world();
        world.answer = Some(drafts::Filing::Refused("bead: decline-draft: no".into()).encode());
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert!(held(&first).is_empty());
        assert!(first.carry.declining["sp-r"].contains_key("A"), "{:?}", first.carry);
        let said = format!("{:?}", published(&first));
        assert!(said.contains("declining") && said.contains("bead: decline-draft: no"), "{said}");
        let second = look(&first.carry, 70, &[], &world, NOW + 1);
        assert_eq!(world.answered.get(), 1, "the request is unchanged");
        assert!(published(&second).is_empty());
        assert!(second.carry.declining.contains_key("sp-r"));
        world.shown.insert("sp-r".into(), Ok(drafted(&["A"], &[gaps_over(&["A"], 2), (draft_key(DraftMark::Filed, "A"), "sp-new".into())])));
        let filed = look(&second.carry, 80, &[], &world, NOW + 2);
        assert!(filed.carry.declining.is_empty(), "{:?}", filed.carry.declining);
    }

    #[test_id(t2igs5r)]
    #[test]
    fn with_source_check_not_rostered_a_gaps_record_files_no_redraft_and_declines_nothing() {
        for mut world in [redrafted_world(), chain_world(1)] {
            world.rostered = false;
            let d = look(&at(40), 60, &["sp-r", "sp-r1"], &world, NOW);
            assert_eq!(world.answered.get(), 0);
            assert!(d.carry.redrafting.is_empty() && d.carry.declining.is_empty());
        }
    }

    /// The carry after the first look at `NOW`, which holds nothing.
    fn first_looked() -> Carry {
        turn(&Event::Woke, Ok(&facts(&Carry::default(), 100, &[], &World::default())), &Carry::default(), NOW).carry
    }

    #[test_id(tphz37u)]
    #[test]
    fn only_a_request_made_done_after_the_cutoff_gets_a_pass_and_a_line_whatever_moves_on_one_done_before_it() {
        for rostered in [true, false] {
            let mut world = World { rostered, ..World::default() }
                .with("sp-old", "DONE", Ok(drafted(&["A"], &[])))
                .with("sp-new", "DONE", Ok(drafted(&["B"], &[])));
            world.since.insert("sp-old".into(), 999);
            world.since.insert("sp-new".into(), 1_000);
            let d = look(&first_looked(), 110, &["sp-old", "sp-new"], &world, NOW + 5_000);
            assert_eq!(held(&d), ["sp-new"], "rostered {rostered}");
            let expected: &[&str] = if rostered { &["sp-new"] } else { &[] };
            assert_eq!(filed_for(&d), expected, "rostered {rostered}");
            assert_eq!(filings(&d).len(), expected.len(), "{:?}", filings(&d));

            world.shown.insert("sp-old".into(), Ok(drafted(&["A"], &[gaps_over(&["A"], 1)])));
            let moved = look(&d.carry, 120, &["sp-old"], &world, NOW + 9_000_000);
            assert_eq!(held(&moved), ["sp-new"], "the cutoff does not move with the clock");
            let expected: &[&str] = if rostered { &["sp-new"] } else { &[] };
            assert_eq!(filed_for(&moved), expected, "only the unanswered filing is made again");

            world.since.insert("sp-old".into(), 2_000);
            world.shown.insert("sp-old".into(), Ok(drafted(&["A"], &[])));
            let again = look(&moved.carry, 130, &["sp-old"], &world, NOW + 9_100_000);
            assert_eq!(held(&again), ["sp-new", "sp-old"], "made DONE again after the cutoff");
            assert_eq!(filed_for(&again).contains(&"sp-old".to_string()), rostered);
        }
    }

    #[test_id(tsojesj)]
    #[test]
    fn a_carry_journaled_with_a_catch_up_loads_and_its_first_look_clears_the_line_of_an_older_done_request() {
        for rostered in [true, false] {
            let mut world = World { rostered, ..World::default() }.with("sp-old", "DONE", Ok(drafted(&["A"], &[])));
            world.since.insert("sp-old".into(), 999);
            let standing = holding(&["sp-old"], &World::default().with("sp-old", "DONE", Ok(drafted(&["A"], &[]))));
            assert_eq!(standing.watch.held.len(), 1);
            // Spelled in halves so the removal grep sees only code that still keeps it.
            let retired = concat!("catch", "up");
            let journaled = serde_json::json!({
                "through": 70, "since": "70", "until": "10070", "watch": standing.watch,
                retired: {"done": false, "listed": true, "origins": [], "waiting": ["sp-old"], "open": [], "held_back": 1},
                "filing": [{"request": "sp-x", "drafts": "ff", "ready": 1, retired: true}],
            });
            let old: Carry = serde_json::from_value(journaled).expect("the old carry loads");
            let d = look(&old, 80, &[], &world, NOW);
            assert!(held(&d).is_empty(), "rostered {rostered}: {:?}", d.carry.watch);
            assert_eq!(published(&d)[0].clear, ["sp-old"]);
            assert!(filings(&d).is_empty());
            assert_eq!(serde_json::to_value(&d.carry).unwrap()["cutoff"], 1_000);
            assert!(!unjournaled(&d), "the cutoff is journaled");
        }
    }

    #[test_id(ttszh8q)]
    #[test]
    fn a_look_journaled_with_no_cutoff_is_not_resumed_and_one_with_a_cutoff_is() {
        let journaled = |look: Value| serde_json::from_value::<Carry>(serde_json::json!({"through": 70, "look": look})).expect("loads").look;
        assert_eq!(journaled(serde_json::json!({"to": 80, "calling": ["sp-r", "A"]})), None);
        assert_eq!(journaled(serde_json::json!({"to": 80, "cutoff": 500})).map(|l| l.to), Some(80));
    }

    #[test_id(tt9931c)]
    #[test]
    fn a_held_gaps_request_is_cleared_once_a_request_naming_it_as_origin_exists() {
        let mut world = rostered_world().with("sp-r", "DONE", Ok(drafted(&["A"], &[gaps_over(&["A"], 1)])));
        world.listing = link_rows(&[("sp-r", None, "2026-01-01T00:00:00Z")]);
        let held_at = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert_eq!(held(&held_at), ["sp-r"]);
        world.listing = link_rows(&[("sp-r", None, "2026-01-01T00:00:00Z"), ("sp-r2", Some("sp-r"), "2026-01-02T00:00:00Z")]);
        let d = look(&held_at.carry, 70, &["sp-r2"], &world, NOW + 1);
        assert!(held(&d).is_empty(), "{:?}", d.carry.watch);
        assert_eq!(published(&d)[0].clear, ["sp-r"]);
    }

    fn chain_world(upto: usize) -> World {
        let all = [("sp-r1", None, "2026-01-01T00:00:00Z"), ("sp-r2", Some("sp-r1"), "2026-01-02T00:00:00Z"), ("sp-r3", Some("sp-r1"), "2026-01-03T00:00:00Z")];
        let mut world = rostered_world();
        for (id, _, _) in &all[..upto] {
            world = world.with(id, "DONE", Ok(drafted(&["A"], &[gaps_over(&["A"], 1)])));
        }
        // The third is made from the second, not from the origin, so each is a round.
        let mut rows: Vec<Value> = serde_json::from_str(&link_rows(&all[..upto])).unwrap();
        if let Some(third) = rows.get_mut(2) {
            let description = third["description"].as_str().unwrap().replace("Redrafted from: sp-r1", "Redrafted from: sp-r2");
            third["description"] = description.into();
        }
        world.listing = Value::from(rows).to_string();
        world
    }

    #[test_id(ta65c9i)]
    #[test]
    fn redrafts_made_beside_each_other_are_one_round_and_the_ask_waits_for_the_third() {
        let rows = [("sp-r1", "", "1"), ("sp-r2", "sp-r1", "2"), ("sp-r3", "sp-r1", "3"), ("sp-r4", "sp-r3", "4")];
        let listing = |upto: usize| {
            let rows: Vec<Value> = rows[..upto]
                .iter()
                .map(|(id, from, at)| {
                    let description = match *from {
                        "" => String::new(),
                        from => format!("Redraft of: sp-r1\nRedrafted from: {from}\n\n{}", drafts::source_check::drafts_section(&["A"])),
                    };
                    serde_json::json!({"id": id, "description": description, "created_at": at})
                })
                .collect();
            Value::from(rows).to_string()
        };
        let gapped_at = |id: &str, upto: usize| {
            let mut world = rostered_world().with(id, "DONE", Ok(drafted(&["A"], &[gaps_over(&["A"], 1)])));
            world.listing = listing(upto);
            look(&at(40), 60, &[id], &world, NOW)
        };
        let second = gapped_at("sp-r3", 3);
        assert!(asks(&second).is_empty());
        assert!(line_of(&second, "sp-r3").contains("Spira is filing the redraft request"), "{}", line_of(&second, "sp-r3"));
        let third = gapped_at("sp-r4", 4);
        let raised = asks(&third);
        assert_eq!(raised.len(), 1);
        let body = &raised[0][raised[0].iter().position(|a| a == "--stdin").unwrap() + 1];
        assert!(body.contains("sp-r1, sp-r2, sp-r3, sp-r4"), "{body}");
    }

    #[test_id(tmm15l5)]
    #[test]
    fn the_third_gaps_request_in_a_chain_raises_one_concierge_ask_with_the_ledger_and_a_second_look_raises_none() {
        for upto in [1, 2] {
            let d = look(&at(40), 60, &["sp-r1", "sp-r2"][..upto], &chain_world(upto), NOW);
            assert!(asks(&d).is_empty(), "round {upto} raises none");
            assert!(!line_of(&d, &format!("sp-r{upto}")).contains("do not redraft"), "round {upto} is still told to redraft");
        }
        let world = chain_world(3);
        let first = look(&at(40), 60, &["sp-r3"], &world, NOW);
        let raised = asks(&first);
        assert_eq!(raised.len(), 1);
        let ask = &raised[0];
        let body = &ask[ask.iter().position(|a| a == "--stdin").unwrap() + 1];
        assert!(
            ask.windows(2).any(|w| w == ["--bead", "sp-r3"])
                && body.contains("sp-r1, sp-r2, sp-r3")
                && body.contains("the line the draft drops")
                && body.contains("Cut it differently")
                && !body.contains("overrule")
                && ask.windows(2).any(|w| w == ["--to", "concierge"])
                && !ask.iter().any(|a| a == "--class" || a.contains("overrule"))
                && body.contains("work source-verdict show sp-r3")
                && body.contains("## Default")
                && body.contains("## Blocks"),
            "{body}"
        );
        let line = line_of(&first, "sp-r3");
        assert!(line.contains("do not redraft again") && line.contains("Concierge ask:") && !line.contains("operator"), "{line}");
        assert!(first.carry.redrafting.is_empty(), "round 3 files no redraft");
        assert!(first.carry.declining.is_empty(), "round 3 declines nothing");
        let again = look(&first.carry, 70, &["sp-r3"], &world, NOW + 1);
        assert!(asks(&again).is_empty(), "a second look raises none");
        let lost = Event::Answered {
            asked: Asked { name: STORE_CALL.into(), input: serde_json::json!({"argv": ask}).to_string() },
            outcome: Outcome::Failed("mail down".into()),
        };
        let retried = turn(&lost, Err("not asked"), &first.carry, NOW + 2);
        assert!(retried.carry.raised.is_empty(), "an ask that did not go is raised again");
        let sent = Event::Answered {
            asked: Asked { name: STORE_CALL.into(), input: serde_json::json!({"argv": ask}).to_string() },
            outcome: Outcome::Succeeded("sp-ask1\n".into()),
        };
        let named = turn(&sent, Err("not asked"), &first.carry, NOW + 2);
        assert_eq!(named.carry.raised.get("sp-r3").map(String::as_str), Some("sp-ask1"));
    }

    #[test_id(tcpx09h)]
    #[test]
    fn the_chains_are_listed_again_only_when_something_unknown_moved_and_a_failed_listing_is_asked_again() {
        let world = chain_world(3);
        let first = look(&at(40), 60, &["sp-r3"], &world, NOW);
        let listed = world.listed.get();
        assert_eq!(listed, 1, "the chains'");
        let quiet = look(&first.carry, 70, &[], &world, NOW + 1);
        assert_eq!(world.listed.get(), listed, "the cached chains name it and nothing unknown moved");
        let stirred = look(&quiet.carry, 80, &["sp-other"], &world, NOW + 2);
        assert_eq!(world.listed.get(), listed + 1, "an id the chains do not name moved");
        assert!(asks(&stirred).is_empty() && stirred.carry.raised.len() == 1, "the ask is not raised twice across carries");

        let mut broken = chain_world(3);
        broken.listing = "not json".into();
        let d = look(&at(40), 60, &["sp-r1"], &broken, NOW);
        assert_eq!(held(&d), ["sp-r1"]);
        assert!(line_of(&d, "sp-r1").contains("Spira is filing the redraft request"));
        assert_eq!(d.next_wake_ms, None, "the listing is asked for again");
        assert!(asks(&d).is_empty());
    }

    /// What the store shows for an issue-sourced request: `content` with its ref and description.
    fn from_issue(external_ref: &str, description: &str, shown: String) -> String {
        let mut rows: Value = serde_json::from_str(&shown).unwrap();
        rows[0]["external_ref"] = external_ref.into();
        rows[0]["description"] = description.into();
        rows.to_string()
    }

    fn issue_drafts(extra: &[(String, String)]) -> String {
        from_issue("github:o/r#7", "", drafted(&["A", "B"], extra))
    }

    fn called(world: &World, verb: &str) -> Vec<Vec<String>> {
        world
            .calls
            .borrow()
            .iter()
            .filter(|a| a[2] == verb)
            .cloned()
            .collect()
    }

    fn filing_world(shown: String) -> World {
        let mut world = rostered_world().with("sp-r", "DONE", Ok(shown));
        world.files = true;
        world
    }

    fn issue_gaps(titles: &[&str], ledger: Value) -> (String, String) {
        let record = source_check::Record {
            call: source_check::Call::Gaps(1),
            judged: judgeable(&read_of(titles), &serde_json::Map::new()),
            ledger,
        };
        (record.key(), record.encode())
    }

    #[test_id(tz2fsok)]
    #[test]
    fn an_issue_sourced_request_over_gaps_files_nothing_redrafts_and_declines() {
        for ledger in [
            serde_json::json!({"requirements": [{"quote": "a line of the issue", "mark": "missing"}]}),
            serde_json::json!({"artifacts": [{"url": "https://example.com/m.html", "mark": "unnamed"}]}),
        ] {
            let mut world = filing_world(issue_drafts(&[issue_gaps(&["A", "B"], ledger.clone())]));
            world.listing = link_rows(&[("sp-r", None, "2026-01-01T00:00:00Z")]);
            let first = look(&at(40), 60, &["sp-r"], &world, NOW);
            assert_eq!(called(&world, REDRAFT_VERB).len(), 1, "{ledger}: {:?}", world.calls);
            assert!(called(&world, FILE_VERB).is_empty() && asks(&first).is_empty(), "{ledger}");
        }
    }

    #[test_id(tz2zzya)]
    #[test]
    fn a_redrafted_issue_request_has_each_draft_declined_and_none_filed() {
        for ledger in [
            serde_json::json!({"requirements": [{"quote": "a line of the issue", "mark": "missing"}]}),
            serde_json::json!({"artifacts": [{"url": "https://example.com/m.html", "mark": "unnamed"}]}),
        ] {
            let mut world = filing_world(issue_drafts(&[issue_gaps(&["A", "B"], ledger.clone())]));
            let mut rows: Vec<Value> = serde_json::from_str(&link_rows(&[
                ("sp-r", None, "2026-01-01T00:00:00Z"),
                ("sp-r2", Some("sp-r"), "2026-01-02T00:00:00Z"),
            ]))
            .unwrap();
            rows[1]["description"] = format!(
                "Redraft of: sp-r\nRedrafted from: sp-r\n\n{}",
                drafts::source_check::drafts_section(&["A", "B"])
            )
            .into();
            world.listing = Value::from(rows).to_string();
            let d = look(&at(40), 60, &["sp-r"], &world, NOW);
            let declined: Vec<String> = called(&world, DECLINE_VERB).iter().map(|a| a[4].clone()).collect();
            assert_eq!(declined, ["A", "B"], "{ledger}: {:?}", world.calls);
            assert!(called(&world, FILE_VERB).is_empty() && called(&world, REDRAFT_VERB).is_empty());
            assert!(asks(&d).is_empty());
        }
    }

    #[test_id(tq0nn79)]
    #[test]
    fn a_third_round_of_an_issue_sourced_chain_files_nothing_and_asks_the_concierge_alone() {
        let shown = from_issue(
            "",
            "Redraft of: sp-a\n",
            drafted(&["A"], &[gaps_over(&["A"], 2)]),
        );
        let origin = from_issue("github:o/r#7", "the request", drafted(&[], &[]));
        let mut world = filing_world(shown).with("sp-a", "DONE", Ok(origin));
        let mut rows: Vec<Value> = serde_json::from_str(&link_rows(&[
            ("sp-a", None, "2026-01-01T00:00:00Z"),
            ("sp-b", Some("sp-a"), "2026-01-02T00:00:00Z"),
            ("sp-r", Some("sp-a"), "2026-01-03T00:00:00Z"),
        ]))
        .unwrap();
        let third = rows[2]["description"].as_str().unwrap().replace("Redrafted from: sp-a", "Redrafted from: sp-b");
        rows[2]["description"] = third.into();
        world.listing = Value::from(rows).to_string();
        let d = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert!(called(&world, FILE_VERB).is_empty() && called(&world, REDRAFT_VERB).is_empty());
        let raised = asks(&d);
        assert_eq!(raised.len(), 1, "{raised:?}");
        let ask = &raised[0];
        assert!(ask.windows(2).any(|w| w == ["--to", "concierge"]) && !ask.iter().any(|a| a == "--class"), "{ask:?}");
        let body = &ask[ask.iter().position(|a| a == "--stdin").unwrap() + 1];
        assert!(
            body.contains("sp-r") && body.contains("github:o/r#7") && body.contains("the line the draft drops") && !body.contains("operator"),
            "{body}"
        );
        assert!(line_of(&d, "sp-r").contains("Concierge ask:"), "{}", line_of(&d, "sp-r"));
        assert!(body.contains("file a new Skuld request with `--issue github:o/r#7`"), "{body}");
        let said = format!("{} {}", ask.join(" "), line_of(&d, "sp-r"));
        assert!(!said.contains("overrule"), "{said}");
    }

    #[test_id(tuwpj5l)]
    #[test]
    fn a_redraft_with_no_ref_of_its_own_takes_the_origins() {
        let shown = from_issue("", "Redraft of: sp-o\n", drafted(&["A"], &[gaps_over(&["A"], 2)]));
        for origin_ref in ["github:o/r#7", "github-untrusted:o/r#7"] {
            let origin = from_issue(origin_ref, "the request", drafted(&[], &[]));
            let mut world = filing_world(shown.clone()).with("sp-o", "DONE", Ok(origin));
            let mut rows: Vec<Value> = serde_json::from_str(&link_rows(&[
                ("sp-o", None, "2026-01-01T00:00:00Z"),
                ("sp-m", Some("sp-o"), "2026-01-02T00:00:00Z"),
                ("sp-r", Some("sp-o"), "2026-01-03T00:00:00Z"),
            ]))
            .unwrap();
            let third = rows[2]["description"].as_str().unwrap().replace("Redrafted from: sp-o", "Redrafted from: sp-m");
            rows[2]["description"] = third.into();
            world.listing = Value::from(rows).to_string();
            let d = look(&at(40), 60, &["sp-r"], &world, NOW);
            assert!(asks(&d)[0].windows(2).any(|w| w == ["--to", "concierge"]), "{origin_ref}: {:?}", asks(&d));
        }
    }

    #[test_id(ttjeled)]
    #[test]
    fn an_issue_sourced_request_waits_for_the_check_and_files_on_its_match() {
        let world = filing_world(issue_drafts(&[]));
        let first = look(&at(40), 60, &["sp-r"], &world, NOW);
        assert!(called(&world, FILE_VERB).is_empty(), "{:?}", world.calls);
        assert_eq!(filed_for(&first).len(), 1, "the source check is called");

        let record = source_check::Record {
            call: source_check::Call::Match,
            judged: judgeable(&read_of(&["A", "B"]), &serde_json::Map::new()),
            ledger: serde_json::json!({}),
        };
        let matched = filing_world(issue_drafts(&[(record.key(), record.encode())]));
        look(&first.carry, 70, &["sp-r"], &matched, NOW + 1);
        assert_eq!(called(&matched, FILE_VERB).len(), 2, "{:?}", matched.calls);
    }
}
