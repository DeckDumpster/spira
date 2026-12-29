//! The ops pane as a navigable tree (sp-5j35g5, per Ryan 2026-10-09). Every line is a node; any
//! node with children is AUTO (sized by the space left), OPEN (shown whole, with everything under
//! it) or COLLAPSED (its own line only), at every depth: a section, a state, a transition.
//! The frame is cut to the pane exactly: lines are truncated, never wrapped.
//!
//! In AUTO, the pane gives up detail only as far as it is forced to, deepest and least important
//! first: RECENT, HOLDS, REFUSED, BLOCKED and DRIFT thin out; then the state machine drops its idle
//! transitions, then its empty states, then folds the rest into their states; then REWORK
//! shortens; then NOW folds each dwarf's output. ROUND and NOW themselves are never cut.
//! Anything AUTO removed comes back on the next frame once there is room or it is not empty.
//!
//! Everything here is pure (view, choices, size in; lines out) so it is tested without a terminal.

#[cfg(test)]
use crate::lcview::TEAL;
use crate::lcview::{ask_tag, cut, repo_tag, wrap, AccountUsage, FullAt, Item, UsageWindow, View};
use spira_store::asks::{without_rulings, Lookup};
use std::collections::{HashMap, HashSet};

const B: &str = "\x1b[1m";
const D: &str = "\x1b[2m";
const R: &str = "\x1b[0m";
const RED: &str = "\x1b[31m";
const YEL: &str = "\x1b[33m";
const GRN: &str = "\x1b[32m";
const CYN: &str = "\x1b[36m";
const REV: &str = "\x1b[7m";

// The order AUTO gives detail up in, first to last (lower goes first).
const R_RECENT_SOME: u16 = 10;
const R_RECENT_ALL: u16 = 11;
const R_HOLD_FOLD: u16 = 12;
const R_HOLD_ALL: u16 = 13;
const R_REFUSED_SOME: u16 = 14;
const R_REFUSED_ALL: u16 = 15;
const R_BLOCKED_SOME: u16 = 16;
const R_BLOCKED_ALL: u16 = 17;
const R_DRIFT: u16 = 18;
/// Folded, the repository table still says its totals.
const R_REPOS_FOLD: u16 = 19;
/// The row the repositories with nothing open sit behind; `+` keeps it off any repository's name.
pub(crate) const REPOS_IDLE: &str = "repos/+idle";
// EPICS gives up its hold lines first, then folds each repo to its own line.
const R_EPIC_HOLDS: u16 = 19;
// The state machine gives up, in order (per Ryan 2026-10-09): idle transitions, beads past each
// state's oldest three, empty states, the oldest three, then folds each state's transitions.
const R_IDLE_EDGE: u16 = 20;
const R_STATE_BEADS_MORE: u16 = 21;
const R_EMPTY_STATE: u16 = 22;
const R_STATE_BEADS: u16 = 23;
const R_STATE_FOLD: u16 = 24;
const R_TERMINAL: u16 = 25;
const R_EPIC_FOLD: u16 = 26;
const R_INFLIGHT_FOLD: u16 = 41;
const R_NOW_FOLD: u16 = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    #[default]
    Auto,
    Open,
    Collapsed,
}

impl Mode {
    pub fn next(self) -> Mode {
        match self {
            Mode::Auto => Mode::Open,
            Mode::Open => Mode::Collapsed,
            Mode::Collapsed => Mode::Auto,
        }
    }
}

/// One line of the pane and what hangs under it. `elide` is the rank at which AUTO may remove the
/// line itself, `fold` the rank at which it may hide the children; `auto_open` false means AUTO
/// starts it folded (detail shown only on request).
#[derive(Debug, Clone, Default)]
pub struct Node {
    pub key: String,
    pub line: String,
    pub kids: Vec<Node>,
    pub elide: Option<u16>,
    pub fold: Option<u16>,
    pub auto_open: bool,
    /// The line drawn instead of `line` while the node is showing its children.
    pub open_line: Option<String>,
}

impl Node {
    fn new(key: impl Into<String>, line: impl Into<String>) -> Node {
        Node {
            key: key.into(),
            line: line.into(),
            auto_open: true,
            ..Default::default()
        }
    }
    fn kids(mut self, k: Vec<Node>) -> Node {
        self.kids = k;
        self
    }
    fn elide(mut self, r: u16) -> Node {
        self.elide = Some(r);
        self
    }
    fn fold(mut self, r: u16) -> Node {
        self.fold = Some(r);
        self
    }
    fn open_line(mut self, l: impl Into<String>) -> Node {
        self.open_line = Some(l.into());
        self
    }
    fn closed(mut self) -> Node {
        self.auto_open = false;
        self
    }
}

/// Item i of a list is removed at the lowest rank whose cap it reaches: `[(5, 30), (2, 31)]`
/// keeps five until rank 30, then two until rank 31.
fn ranked(nodes: Vec<Node>, caps: &[(usize, u16)]) -> Vec<Node> {
    nodes
        .into_iter()
        .enumerate()
        .map(|(i, n)| {
            match caps
                .iter()
                .filter(|(cap, _)| i >= *cap)
                .map(|(_, r)| *r)
                .min()
            {
                Some(r) => n.elide(r),
                None => n,
            }
        })
        .collect()
}

/// Interaction state the operator controls: a mode per node path (persisted by the binary), the
/// selected node, and a scroll offset.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Ui {
    /// The repository the pane is narrowed to.
    #[serde(default)]
    pub repo: Option<String>,
    pub modes: HashMap<String, Mode>,
    #[serde(default)]
    pub selected: String,
    #[serde(skip)]
    pub scroll: usize,
}

impl Ui {
    pub fn mode(&self, key: &str) -> Mode {
        self.modes.get(key).copied().unwrap_or_default()
    }
    pub fn set(&mut self, key: &str, m: Mode) {
        if m == Mode::Auto {
            self.modes.remove(key);
        } else {
            self.modes.insert(key.into(), m);
        }
    }
    pub fn cycle(&mut self, key: &str) {
        let m = self.mode(key).next();
        self.set(key, m);
    }
    /// Back to AUTO for this node and everything under it.
    pub fn reset(&mut self, key: &str) {
        let sub = format!("{key}/");
        self.modes.retain(|k, _| k != key && !k.starts_with(&sub));
    }
}

/// The parent of a node path (`state/READY/WORKING` → `state/READY`).
pub fn parent_key(key: &str) -> Option<&str> {
    key.rsplit_once('/').map(|(p, _)| p)
}

/// A laid-out frame: the lines to draw, which screen row is which node, and the visible nodes in
/// order with whether each has children and is showing them (for navigation).
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub lines: Vec<String>,
    pub rows: Vec<(usize, String)>,
    pub order: Vec<String>,
    pub nodes: HashMap<String, (bool, bool)>,
    pub all_keys: HashSet<String>,
}

fn dot(red: bool) -> String {
    if red {
        format!(" {RED}●{R}")
    } else {
        String::new()
    }
}

/// In a narrowed view, the mark on a figure no one repository owns.
fn all_repos(v: &View) -> String {
    match v.narrowed {
        Some(_) => format!(" {D}[all repos]{R}"),
        None => String::new(),
    }
}

/// In a narrowed view, the mark on a thing that names no repository.
fn no_repo(v: &View) -> String {
    match v.narrowed {
        Some(_) => format!(" {D}[no repo]{R}"),
        None => String::new(),
    }
}

fn banner(v: &View) -> Vec<String> {
    let mut out: Vec<String> = v
        .narrowed
        .iter()
        .map(|repo| {
            format!(
                "{REV}{B} ONLY {repo} {R} {YEL}f: all repos · capacity is not {repo}'s alone{R}"
            )
        })
        .collect();
    out.push(format!(
        "{B}SPIRA{R} {D}{}{R}  release {B}{}{R}  {}  dwarves {B}{}/{}{R}{}  {D}refresh {}ms  {}{R}{}",
        v.clock,
        v.release,
        if v.world_running {
            format!("{GRN}world RUNNING{R}")
        } else {
            format!("{RED}world {}{R}", cut(&v.world, 24))
        },
        v.working,
        v.ceiling,
        all_repos(v),
        v.gather_ms,
        crate::lcview::collect_label(v),
        crate::lcview::failing_label(v, 80)
            .map(|l| format!("  {RED}{l}{R}"))
            .unwrap_or_default()
    ));
    // The running pass, pinned under the banner so it is visible whatever is collapsed or
    // scrolled (per Ryan 2026-10-09); ROUND's pass subsection keeps the detail.
    if let Some(p) = v.progress.as_ref().filter(|p| p.running(v.now)) {
        out.push(pass_line(p, v.now));
    }
    if let Some(l) = crate::lcview::read_age_notice(v) {
        out.push(l);
    }
    if !v.errors.is_empty() {
        let first = v.errors.first().cloned().unwrap_or_default();
        let more = if v.errors.len() > 1 {
            format!(" (+{} more)", v.errors.len() - 1)
        } else {
            String::new()
        };
        out.push(format!(
            "{RED}  source failed: {}{more}{R}",
            cut(&first, 90)
        ));
    }
    out
}

/// The width each sign-in's row must fit whole: 84 columns less the deepest row's indent.
const ROW_COLS: usize = 78;
/// Shortening steps, cumulative: the estimate, separators, filler words, then a long name;
/// never a reading.
const TIGHTEST: u8 = 4;
/// What the last step cuts an account's name to.
const NAME_CUT: usize = 12;

/// Share left of a window whose probe reports percent used.
pub fn pct_left(used: i64) -> i64 {
    (100 - used).max(0)
}

/// The in-rotation sign-in with the least percent left across its live windows.
pub fn tightest_account(accounts: &[AccountUsage]) -> Option<(&AccountUsage, &'static str, i64)> {
    accounts
        .iter()
        .filter(|a| !a.out)
        .flat_map(|a| {
            [("5h", a.five_hour), ("7d", a.seven_day)]
                .into_iter()
                .filter_map(move |(label, w)| Some((100 - w.pct?, label, a)))
        })
        .min_by_key(|(left, _, _)| *left)
        .map(|(left, label, a)| (a, label, left.max(0)))
}

/// Rounded extrapolation duration: single coarse unit, no `~`, no minutes on hours.
fn coarse_dur(secs: i64) -> String {
    let secs = secs.max(0);
    let mins = (secs + 30) / 60;
    if mins < 1 {
        return "<1m".into();
    }
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = (secs + 1800) / 3600;
    if hours < 24 {
        return format!("{hours}h");
    }
    let days = (hours + 12) / 24;
    format!("{days}d")
}

/// Text for the 7-day fill estimate; `None` when no estimate exists.
pub fn full_in_text(full: FullAt, now: i64) -> Option<String> {
    match full {
        FullAt::At(at) => Some(format!("full in {}", coarse_dur(at - now))),
        FullAt::Full => Some("FULL".into()),
        FullAt::NotBeforeReset => Some("not full before reset".into()),
        FullAt::Unknown => None,
    }
}

/// Whole minutes since observation when at least the stale bound; `None` while fresh or unread.
pub fn stale_age_mins(observed_at: Option<i64>, now: i64) -> Option<i64> {
    use crate::health::sections::RATELIM_STALE_SECS;
    observed_at
        .map(|at| now - at)
        .filter(|&age| age >= RATELIM_STALE_SECS)
        .map(|age| age / 60)
}

/// The builder sign-ins as a group: counts and tightest on the header, one row per sign-in under
/// its kind when there is more than one. Only the operator folds it: AUTO never hides a sign-in.
pub fn capacity_node(v: &View) -> Node {
    let head = |rest: String| format!("{B}CAPACITY{R}{}  {rest}", all_repos(v));
    let group = |line: String| Node::new("capacity", line);
    if v.accounts.is_empty() {
        return group(head(format!("{B}?{R} {D}sign-in list unread{R}")));
    }
    let tightest =
        tightest_account(&v.accounts).map_or(format!("{D}no reading{R}"), |(a, label, left)| {
            format!(
                "tightest {} {} {}{left}% left{R} of {label}",
                a.kind,
                cut(&a.name, NAME_CUT),
                band(100 - left)
            )
        });
    let counts = |of: &[&AccountUsage]| {
        let out = of.iter().filter(|a| a.out).count();
        let red = if out > 0 { RED } else { "" };
        format!("{B}{}{R} in rotation · {red}{out} out{R}", of.len() - out)
    };
    let all: Vec<&AccountUsage> = v.accounts.iter().collect();
    let line = head(format!("{} · {tightest}", counts(&all)));
    let row = |key: String, a: &AccountUsage, show_kind: bool| {
        Node::new(key, account_line(a, v.now, show_kind))
    };
    let mut kinds: Vec<&str> = Vec::new();
    for a in &all {
        if !kinds.contains(&a.kind.as_str()) {
            kinds.push(&a.kind);
        }
    }
    let kids = if kinds.len() < 2 {
        all.iter()
            .enumerate()
            .map(|(i, a)| row(format!("capacity/{i}"), a, true))
            .collect()
    } else {
        kinds
            .iter()
            .map(|kind| {
                let of: Vec<&AccountUsage> =
                    all.iter().filter(|a| a.kind == *kind).copied().collect();
                let rows = of
                    .iter()
                    .enumerate()
                    .map(|(i, a)| row(format!("capacity/{kind}/{i}"), a, false))
                    .collect();
                Node::new(
                    format!("capacity/{kind}"),
                    format!("{B}{kind}{R}  {}", counts(&of)),
                )
                .kids(rows)
            })
            .collect()
    };
    group(line).kids(kids)
}

fn account_line(a: &AccountUsage, now: i64, show_kind: bool) -> String {
    (0..TIGHTEST)
        .map(|tight| account_clause(a, now, show_kind, tight))
        .find(|l| visible_len(l) <= ROW_COLS)
        .unwrap_or_else(|| account_clause(a, now, show_kind, TIGHTEST))
}

fn band(pct: i64) -> &'static str {
    if pct >= 90 {
        RED
    } else if pct >= 70 {
        YEL
    } else {
        GRN
    }
}

/// `at` as a US Pacific clock time, with the weekday when it is not `now`'s day.
pub fn pacific_clock(at: i64, now: i64) -> Option<String> {
    let zone = jiff::tz::db().get("America/Los_Angeles").ok()?;
    let zoned = |t| Some(jiff::Timestamp::from_second(t).ok()?.to_zoned(zone.clone()));
    let (at, now) = (zoned(at)?, zoned(now)?);
    let format = if at.date() == now.date() {
        "%H:%M"
    } else {
        "%a %H:%M"
    };
    Some(at.strftime(format).to_string())
}

fn account_clause(a: &AccountUsage, now: i64, show_kind: bool, tight: u8) -> String {
    let name = if tight >= 4 {
        cut(&a.name, NAME_CUT)
    } else {
        a.name.clone()
    };
    let name = if show_kind {
        format!("{} {name}", a.kind)
    } else {
        name
    };
    let sep = if tight >= 2 { " " } else { " · " };
    let out = match (a.out, tight >= 2) {
        (false, _) => String::new(),
        (true, false) => format!(" {RED}OUT of rotation{R}"),
        (true, true) => format!(" {RED}OUT{R}"),
    };
    let name = format!("{name}{out}");
    let live = |w: UsageWindow| w.pct.is_some() || w.resets_at.is_some();
    if let Some(probe) = [a.five_hour, a.seven_day]
        .into_iter()
        .filter(|w| w.pct.is_some_and(|p| p >= 100))
        .filter_map(|w| w.resets_at)
        .max()
    {
        let at = pacific_clock(probe, now).unwrap_or_else(|| "?".into());
        return format!("{name} {RED}USED UP{R}{sep}probe {at}");
    }
    if a.no_usage {
        return format!("{name} {D}reports no usage{R}");
    }
    if a.observed_at.is_none() && !live(a.five_hour) && !live(a.seven_day) {
        return if a.failed {
            format!("{name} {RED}last usage read failed{R}")
        } else {
            format!("{name} {D}usage not read yet{R}")
        };
    }
    let resets = if tight >= 3 { "→" } else { "resets " };
    let mut parts: Vec<String> = [("5h", a.five_hour), ("7d", a.seven_day)]
        .into_iter()
        .filter(|(_, w)| live(*w))
        .map(|(label, w)| {
            let pct = w.pct.map_or("? left".into(), |p| {
                format!("{}{}% left{R}", band(p), pct_left(p))
            });
            let reset = w
                .resets_at
                .and_then(|at| pacific_clock(at, now))
                .unwrap_or_else(|| "?".into());
            format!("{label} {pct} {resets}{reset}")
        })
        .collect();
    if parts.is_empty() {
        parts.push("no live window".into());
    }
    if tight == 0 && live(a.seven_day) {
        if let Some(est) = full_in_text(a.full, now) {
            parts.push(if a.full == FullAt::Full {
                format!("{RED}{est}{R}")
            } else {
                est
            });
        }
    }
    if tight == 0 && !a.costs.is_empty() {
        parts.push(format!("{D}{}{R}", a.costs));
    }
    let ago = if tight >= 3 { "" } else { " ago" };
    if a.failed {
        parts.push(format!("{RED}read failed{R}"));
    }
    if let Some(mins) = stale_age_mins(a.observed_at, now) {
        let line = parts.join(sep);
        return format!("{name} {line} {D}({mins}m{ago}){R}");
    }
    if a.observed_at.is_none() {
        parts.push("age ?".into());
    }
    format!("{name} {}", parts.join(sep))
}

const WAITING_SHOWN: usize = 5;

/// WAITING ON YOU: every open ask addressed to the operator, oldest first, above everything else
/// and never absent: an unreadable store is `?` with its error, not 0.
fn waiting_node(v: &View, wrap_at: usize) -> Node {
    let head = |n: &str, tail: &str| format!("{YEL}{B}WAITING ON YOU{R} {B}{n}{R}{tail}");
    if let Some(e) = &v.decide_error {
        return Node::new("decide", head("?", &format!(" {RED}{}{R}", cut(e, 90))));
    }
    if v.decide.is_empty() {
        return Node::new("decide", head("0", ""));
    }
    // Narrowed, the questions naming no repository have their own five, so none is crowded out.
    let mut taken = [0usize; 2];
    let mut kids: Vec<Node> = v
        .decide
        .iter()
        .filter(|i| {
            let group = usize::from(v.narrowed.is_some() && i.repo.is_empty());
            taken[group] += 1;
            taken[group] <= WAITING_SHOWN
        })
        .map(|i| {
            let class = if i.class.is_empty() {
                String::new()
            } else {
                format!("{D}{}{R} ", i.class)
            };
            Node::new(
                format!("decide/{}", i.id),
                format!(
                    "{YEL}{:<12}{R} {D}{:>4}{R} {class}{}{}{}",
                    i.id,
                    i.age,
                    match v.narrowed {
                        Some(_) if i.repo.is_empty() => format!("{D}[no repo]{R} "),
                        _ => ask_tag(i),
                    },
                    without_rulings(&i.title),
                    if i.note.is_empty() {
                        String::new()
                    } else {
                        format!(" {D}· {}{R}", i.note)
                    }
                ),
            )
            .kids(law_nodes(i, wrap_at))
        })
        .collect();
    let more = v.decide.len() - kids.len();
    if more > 0 {
        kids.push(Node::new("decide/more", format!("{D}+{more} more{R}")));
    }
    Node::new("decide", head(&v.decide.len().to_string(), "")).kids(kids)
}

/// The rulings found for a question, on lines of its own so no title can push them off.
fn law_nodes(i: &Item, wrap_at: usize) -> Vec<Node> {
    let Some(law) = &i.law else {
        return Vec::new();
    };
    let said = match law {
        Lookup::Found(slugs) => {
            let first = |n: usize| {
                let more = match slugs.len() - n {
                    0 => String::new(),
                    left => format!(" (+{left} more)"),
                };
                format!("law: {}{more}", slugs[..n].join(", "))
            };
            (2..=slugs.len())
                .rev()
                .map(first)
                .find(|l| l.chars().count() <= wrap_at)
                .unwrap_or_else(|| first(1))
        }
        Lookup::NoneFound => "law: none found".into(),
        Lookup::Failed => "law: lookup failed".into(),
    };
    wrap(&said, wrap_at)
        .into_iter()
        .enumerate()
        .map(|(n, l)| Node::new(format!("decide/{}/law{n}", i.id), format!("{D}{l}{R}")))
        .collect()
}

/// DUTIES: the open duties agents owe, and the oldest overdue one by id, owner and text; an
/// unreadable store is `?` with its error, not 0.
fn duties_node(v: &View) -> Node {
    let d = &v.duties;
    let mark = no_repo(v);
    let head = |n: &str, tail: &str| format!("{YEL}{B}DUTIES{R}{mark} {B}{n}{R}{tail}");
    if let Some(e) = &d.error {
        return Node::new("duties", head("?", &format!(" {RED}{}{R}", cut(e, 90))));
    }
    let mut line = head(&d.open.to_string(), " open");
    if let Some(o) = d.oldest_overdue.as_ref().filter(|_| d.overdue > 0) {
        line.push_str(&format!(
            " {RED}· {} OVERDUE — {} {} {}{R}",
            d.overdue,
            o.id,
            o.owner,
            o.text.split_whitespace().collect::<Vec<_>>().join(" ")
        ));
    }
    Node::new("duties", line)
}

/// The whole pane as a tree, in Ryan's order: WAITING ON YOU, DUTIES, ROUND, NOW, STATE MACHINE (with each state's
/// beads under it; READY's header and rows carry the claimability NEXT used to show), and DRIFT only as an alarm,
/// BLOCKED, DRIFT, REFUSED, HOLDS, RECENT.
pub fn tree(v: &View) -> Vec<Node> {
    tree_at(v, 100)
}

/// [`tree`] with an error that must be read whole wrapped at `wrap_at` columns.
fn tree_at(v: &View, wrap_at: usize) -> Vec<Node> {
    let mut out = Vec::new();

    out.push(capacity_node(v));
    out.push(waiting_node(v, wrap_at));
    out.push(duties_node(v));
    out.extend(v.programs.lines.iter().map(|l| {
        Node::new(
            "programs",
            format!("{YEL}{B}PROGRAMS{R}{} {RED}{}{R}", no_repo(v), cut(l, 120)),
        )
    }));

    out.extend(v.batcher_stuck.iter().map(|b| {
        let why = crate::lcview::wrap(&b.why, wrap_at)
            .into_iter()
            .enumerate()
            .map(|(i, l)| Node::new(format!("batcher/{}/{i}", b.repo), format!("{RED}{l}{R}")))
            .collect();
        Node::new(
            format!("batcher/{}", b.repo),
            format!("{YEL}{B}BATCHER STUCK{R} {RED}{}{R}", b.repo),
        )
        .kids(why)
    }));

    // DRIFT is an alarm, not a section (per Ryan 2026-10-09): beads whose own commit is on the
    // base while the lifecycle still says READY/REWORK. The content-on-base reconciler closes
    // these within a pass, so a line here means it is behind or down.
    if !v.drift.is_empty() {
        let drift = v
            .drift
            .iter()
            .map(|d| Node::new(format!("drift/{d}"), format!("{RED}{d}{R}")))
            .collect();
        out.push(
            Node::new("drift", format!("{RED}{B}DRIFT{R} {RED}{} READY/REWORK bead(s) already on {} — the content-on-base reconciler is behind{R}", v.drift.len(), v.base))
                .kids(ranked(drift, &[(3, R_DRIFT)])),
        );
    }

    out.extend(repos_node(v));

    if !v.rounds.is_empty() || !v.vm_runs.is_empty() {
        let mut kids: Vec<Node> =
            v.rounds
                .iter()
                .map(|r| {
                    let key = format!("rounds/{}", r.batch);
                    if r.stale {
                        return Node::new(key, format!("{YEL}{}{R}", r.line()));
                    }
                    let staged = r.round.staged.iter().map(|c| {
                        let heads = c
                            .members
                            .iter()
                            .map(|m| m.id.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        Node::new(
                            format!("{key}/staged/{}", c.name),
                            format!(
                                "{B}{}{R} · {} · {} member(s) · head {heads}",
                                c.name,
                                c.state,
                                c.members.len()
                            ),
                        )
                    });
                    let links =
                        r.link_lines().into_iter().enumerate().map(|(i, l)| {
                            Node::new(format!("{key}/link/{i}"), format!("{D}{l}{R}"))
                        });
                    Node::new(key.clone(), r.line()).kids(links.chain(staged).collect())
                })
                .collect();
        kids.extend(v.vm_runs.iter().map(|r| {
            Node::new(
                format!("rounds/vm/{}", r.vm),
                format!("{}{}", r.line(), no_repo(v)),
            )
        }));
        let live = v.rounds.iter().filter(|r| !r.stale).count() + v.vm_runs.len();
        out.push(Node::new("rounds", format!("{B}ROUNDS{R}  {B}{live}{R} live")).kids(kids));
    }
    let single = match &v.round {
        None => Node::new("round", format!("{B}ROUND{R}  {D}none open{R}")),
        Some(r) if !r.live => Node::new(
            "round",
            format!(
                "{B}ROUND{R}  {D}no round running · last: {} {}{R}",
                r.name, r.state
            ),
        ),
        Some(r) => {
            let member_nodes = |round: &crate::lcview::RoundView, key: &str| -> Vec<Node> {
                round
                    .members
                    .iter()
                    .map(|m| {
                        let ej = if m.ejects > 0 {
                            format!("{YEL}ejected {}× before{R} ", m.ejects)
                        } else {
                            String::new()
                        };
                        Node::new(
                            format!("{key}/{}", m.id),
                            format!(
                                "{:<14} {} {}{ej}{}",
                                m.id,
                                m.prio,
                                repo_tag(&m.repo),
                                m.title
                            ),
                        )
                    })
                    .collect()
            };
            let mut kids = member_nodes(r, "round");
            for c in &r.staged {
                let key = format!("round/staged/{}", c.name);
                let head = format!(
                    "{B}{}{R} · {} behind {} · fenced · {} member(s)",
                    c.name,
                    c.state,
                    r.name,
                    c.members.len()
                );
                kids.push(Node::new(key.clone(), head).kids(member_nodes(c, &key)));
            }
            if !r.ejected.is_empty() {
                kids.push(Node::new(
                    "round/ejected",
                    format!("{D}ejected this round: {}{R}", r.ejected.join(" ")),
                ));
            }
            if let Some(p) = v
                .progress
                .as_ref()
                .filter(|p| !p.round.is_empty() && r.name.starts_with(&p.round))
            {
                kids.insert(0, pass_node(p, v.now));
            }
            Node::new(
                "round",
                format!(
                    "{B}ROUND{R}  {B}{}{R} · pass {B}{}{R} · {} · {} · {} member(s)",
                    r.name,
                    r.passes,
                    r.age,
                    r.state,
                    r.members.len()
                ),
            )
            .kids(kids)
        }
    };
    if v.rounds.is_empty() {
        out.push(single);
    }

    if let Some(epics) = epics_node(v) {
        out.push(epics);
    }

    let mut dwarves: Vec<Node> = v
        .now_items
        .iter()
        .map(|i| {
            let name = i.who.split('@').next().unwrap_or("");
            let who = match (i.persona.as_str(), name) {
                ("—" | "", n) => n.to_string(),
                (p, "") => p.to_string(),
                (p, n) => format!("{p}/{n}"),
            };
            let tag = if i.rework {
                format!("{YEL}{B}REWORK{R} ")
            } else {
                String::new()
            };
            let c = match i.out_level.as_str() {
                "bad" => RED,
                "warn" => YEL,
                _ => D,
            };
            let age = if i.out_age.is_empty() {
                String::new()
            } else {
                format!(" {} ago", i.out_age)
            };
            // The bead's title is the first line of the expanded view, whole: on the dwarf's own
            // line it was cut short by everything else there (per Ryan 2026-10-09).
            let title = Node::new(format!("now/{}/title", i.id), format!("{B}{}{R}", i.title));
            let out = std::iter::once(title)
                .chain(i.out.iter().enumerate().map(|(k, l)| {
                    let tail = if k + 1 == i.out.len() {
                        age.as_str()
                    } else {
                        ""
                    };
                    Node::new(format!("now/{}/{k}", i.id), format!("{c}{l}{tail}{R}"))
                }))
                .collect();
            let ran = match i.ran.as_str() {
                "" => String::new(),
                r => format!("{r} · "),
            };
            let head = format!(
                "{CYN}{:<14}{R} {:<12} {tag}{} {}{D}{ran}{} · {}{R}",
                cut(&who, 14),
                i.id,
                i.prio,
                repo_tag(&i.repo),
                i.age,
                i.note
            );
            Node::new(format!("now/{}", i.id), format!("{head} {}", i.title))
                .open_line(head)
                .kids(out)
                .fold(R_NOW_FOLD)
        })
        .collect();
    if dwarves.is_empty() {
        dwarves.push(Node::new("now/none", format!("{D}no dwarf is live{R}")));
    }
    out.push(
        Node::new(
            "now",
            format!(
                "{B}NOW{R}    {B}{}{R} live {D}of {}{}{D} — dwarf · bead · phase{R}",
                v.now_items.len(),
                v.ceiling,
                all_repos(v)
            ),
        )
        .kids(dwarves),
    );

    out.push(inflight_node(v));

    let mut states = Vec::new();
    for st in &v.machine {
        let sk = format!("state/{}", st.name);
        let mut moves = Vec::new();
        for e in &st.edges {
            let glyph = if e.main { "│" } else { "└▶" };
            let label = if e.main {
                e.event.clone()
            } else {
                format!("{} ▶ {}", e.event, e.to)
            };
            let events = e
                .events
                .iter()
                .map(|(name, refused, why)| {
                    let r = if *refused > 0 {
                        format!("  {RED}refused {refused}/h{R} {D}{why}{R}")
                    } else {
                        String::new()
                    };
                    Node::new(
                        format!("{sk}/{}/{name}", e.to),
                        format!("{D}event{R} {name}{r}"),
                    )
                })
                .collect();
            let mut t = Node::new(
                format!("{sk}/{}", e.to),
                format!("{D}{glyph}{R} {:<27}{:>4}/h", cut(&label, 27), e.rate_1h),
            )
            .kids(events)
            .closed();
            if e.rate_1h == 0 {
                t = t.elide(R_IDLE_EDGE);
            }
            moves.push(t);
        }
        if st.no_rework_exit {
            moves.push(Node::new(
                format!("{sk}/no-rework-exit"),
                format!("{RED}└▶ (no exit to REWORK)  ●{R}"),
            ));
        }
        // The beads themselves, under their state (per Ryan 2026-10-09, replacing PIPE).
        let beads = st
            .beads
            .iter()
            .map(|i| {
                // REWORK shows the rejection type up front and its evidence folded underneath
                // (ported from the retired REWORK section, per Ryan 2026-10-09).
                let kind = if i.note.is_empty() || st.name != "REWORK" {
                    String::new()
                } else {
                    format!("{YEL}[{}]{R} ", i.note)
                };
                let note = if i.note.is_empty() || st.name == "REWORK" {
                    String::new()
                } else {
                    format!(" {D}· {}{R}", i.note)
                };
                let claim = if i.claim.is_empty() {
                    String::new()
                } else if i.claim.starts_with('#') {
                    format!("{GRN}{:<4}{R} ", i.claim)
                } else {
                    format!("{YEL}{}{R} ", i.claim)
                };
                let n = Node::new(
                    format!("{sk}/{}", i.id),
                    format!(
                        "{claim}{:<12} {D}{:>4}{R} {} {}{kind}{}{note}",
                        i.id,
                        i.age,
                        i.prio,
                        repo_tag(&i.repo),
                        i.title
                    ),
                );
                if i.why.is_empty() {
                    n
                } else {
                    n.kids(vec![Node::new(
                        format!("{sk}/{}/why", i.id),
                        format!("{D}{}{R}", i.why),
                    )])
                    .closed()
                }
            })
            .collect();
        moves.extend(ranked(
            beads,
            &[(3, R_STATE_BEADS_MORE), (0, R_STATE_BEADS)],
        ));
        let c = if st.name == "REWORK" { YEL } else { "" };
        let detail = if st.detail.is_empty() {
            String::new()
        } else {
            format!("  {}", st.detail)
        };
        let head = if st.name == "READY" {
            let m = if v.next_unknown {
                format!("{YEL}?{R}")
            } else {
                format!("{B}{}{R}", v.next_count)
            };
            let rest = st
                .detail
                .split(" · ")
                .filter(|p| !p.starts_with("claimable "))
                .collect::<Vec<_>>()
                .join(" · ");
            let rest = if rest.is_empty() {
                String::new()
            } else {
                format!("  {rest}")
            };
            let as_of = if v.cannot_tell > 0 {
                format!(" {YEL}cannot tell {}{R}", v.cannot_tell)
            } else {
                String::new()
            };
            format!(
                "{B}{:<12}{R}{B}{:>4}{R} ready · {m} claimable{as_of}{rest}{}",
                st.name,
                crate::lcview::shown(st.count, st.unknown),
                dot(st.red)
            )
        } else {
            format!(
                "{c}{B}{:<12}{R}{B}{:>4}{R}{detail}{}",
                st.name,
                crate::lcview::shown(st.count, st.unknown),
                dot(st.red)
            )
        };
        let mut n = Node::new(sk, head).kids(moves).fold(R_STATE_FOLD);
        if st.count == 0 && !st.unknown && !st.red && !st.no_rework_exit {
            n = n.elide(R_EMPTY_STATE);
        }
        states.push(n);
    }
    states.push(
        Node::new(
            "state/terminal",
            format!("{D}terminal 24h  {}{R}{}", v.terminal, all_repos(v)),
        )
        .elide(R_TERMINAL),
    );
    out.push(
        Node::new(
            "state",
            match v.narrowed {
                Some(_) => format!("{B}STATES{R}  {D}counts now · moves per hour [all repos]{R}"),
                None => format!("{B}STATES{R}  {D}counts now · moves per hour{R}"),
            },
        )
        .kids(states),
    );

    let blocked = v
        .blocked
        .iter()
        .map(|i| {
            Node::new(
                format!("blocked/{}", i.id),
                format!("{} {}{:<26} {}", i.prio, repo_tag(&i.repo), i.note, i.title),
            )
        })
        .collect();
    if !v.blocked.is_empty() {
        out.push(
            Node::new(
                "blocked",
                format!(
                    "{B}BLOCKED{R} {B}{}{R} {D}READY, waiting on a dependency{R}",
                    v.blocked.len()
                ),
            )
            .kids(ranked(blocked, &[(3, R_BLOCKED_SOME), (0, R_BLOCKED_ALL)])),
        );
    }

    let refused = v
        .refused
        .iter()
        .map(|r| {
            Node::new(
                format!("refused/{}", r.what),
                format!(
                    "{:<24}{B}{:>4}{R}  {}{}",
                    cut(&r.what, 24),
                    r.n,
                    r.why,
                    dot(r.red)
                ),
            )
        })
        .collect();
    out.push(
        Node::new(
            "refused",
            format!(
                "{B}REFUSED{R} {D}(1h){R}{} {B}{}{R}",
                all_repos(v),
                v.refused.iter().map(|r| r.n).sum::<i64>()
            ),
        )
        .kids(ranked(refused, &[(2, R_REFUSED_SOME), (0, R_REFUSED_ALL)])),
    );

    let holds = v
        .holds
        .iter()
        .map(|g| {
            let c = if g.kind == "poison" { RED } else { YEL };
            let reasons = g
                .top
                .iter()
                .enumerate()
                .map(|(k, (n, r))| Node::new(format!("holds/{}/{k}", g.kind), format!("{n}× {r}")))
                .collect();
            Node::new(
                format!("holds/{}", g.kind),
                format!("{c}{:<9}{R}{B}{:>4}{R}", g.kind, g.count),
            )
            .kids(reasons)
            .fold(R_HOLD_FOLD)
            .elide(R_HOLD_ALL)
        })
        .collect();
    let hold_sum = v
        .holds
        .iter()
        .map(|g| format!("{} {}", g.kind, g.count))
        .collect::<Vec<_>>()
        .join(" · ");
    out.push(
        Node::new(
            "holds",
            format!(
                "{B}HOLDS{R}  {}",
                if hold_sum.is_empty() {
                    format!("{D}none{R}")
                } else {
                    hold_sum
                }
            ),
        )
        .kids(holds),
    );

    let recent = v
        .recent
        .iter()
        .map(|i| {
            let c = match i.state.as_str() {
                "LANDED" => GRN,
                "REWORK" | "DROPPED" => YEL,
                _ => "",
            };
            Node::new(
                format!("recent/{}", i.id),
                format!(
                    "{D}{:>4}{R} {:<12} {c}{:<11}{R} {}",
                    i.age, i.id, i.state, i.title
                ),
            )
        })
        .collect();
    out.push(
        Node::new("recent", format!("{B}RECENT{R} {D}last transitions{R}"))
            .kids(ranked(recent, &[(3, R_RECENT_SOME), (0, R_RECENT_ALL)])),
    );
    out.push(cost_node(v));
    out
}

/// COST: Spira's own use beside the sessions', tests' and builds'.
fn cost_node(v: &View) -> Node {
    let kids = v
        .cost
        .lines
        .iter()
        .enumerate()
        .map(|(i, l)| Node::new(format!("cost/{i}"), l.clone()))
        .collect();
    Node::new(
        "cost",
        format!("{B}COST{R}{}  {D}{}{R}", no_repo(v), v.cost.head),
    )
    .kids(kids)
}

/// REPOSITORIES: each registered repository's open items and landings; choosing a row narrows the
/// pane to it.
fn repos_node(v: &View) -> Option<Node> {
    if v.repos.is_empty() {
        return None;
    }
    let t = crate::narrow::repo_table(&v.repos, v.narrowed.as_deref(), v.landed_filling.as_deref());
    let width = |head: &str| (head.len() + 1).max(5);
    let columns: String = t
        .heads
        .iter()
        .map(|h| format!("{h:>w$}", w = width(h)))
        .collect();
    let row = |(repo, figures): &crate::narrow::Figures| {
        let name = match *repo {
            "" => "(no repository)",
            r => r,
        };
        let chosen = v.narrowed.as_deref() == Some(*repo);
        let cells: String = t
            .heads
            .iter()
            .zip(figures)
            .map(|(h, n)| format!("{n:>w$}", w = width(h)))
            .collect();
        Node::new(
            format!("repos/{repo}"),
            format!(
                "{}{:<16}{R}{cells}",
                if chosen { REV } else { "" },
                cut(name, 16)
            ),
        )
    };
    let mut kids: Vec<Node> = t.busy.iter().map(row).collect();
    if !t.idle.is_empty() {
        kids.push(
            Node::new(
                REPOS_IDLE,
                format!("{D}{} more with nothing open{R}", t.idle.len()),
            )
            .kids(t.idle.iter().map(row).collect())
            .closed(),
        );
    }
    kids.extend(
        t.unread
            .iter()
            .enumerate()
            .map(|(i, l)| Node::new(format!("repos/+unread{i}"), format!("{RED}{l}{R}"))),
    );
    kids.extend(
        t.quiet
            .iter()
            .enumerate()
            .map(|(i, l)| Node::new(format!("repos/+quiet{i}"), format!("{D}{l}{R}"))),
    );
    let totals = match &t.totals {
        Some(t) => t
            .iter()
            .map(|(n, head)| format!("{B}{n}{R} {head}"))
            .collect::<Vec<_>>()
            .join(" · "),
        None => format!("{RED}totals not read{R}"),
    };
    Some(
        Node::new("repos", format!("{B}REPOSITORIES{R}  {totals}"))
            .open_line(format!("{B}{:<18}{R}{D}{columns}{R}", "REPOSITORIES"))
            .kids(kids)
            .fold(R_REPOS_FOLD),
    )
}

fn inflight_node(v: &View) -> Node {
    let seg = &v.inflight.seg;
    if seg.is_empty() {
        return Node::new(
            "inflight",
            format!("{B}IN FLIGHT{R}  {RED}\u{2699} ? work in flight unread{R}"),
        );
    }
    let colour = if seg.contains('?') { RED } else { "" };
    let mark = all_repos(v);
    let rows = v
        .inflight
        .rows
        .iter()
        .enumerate()
        .map(|(i, r)| {
            Node::new(
                format!("inflight/{i}"),
                crate::health::inflight::row_text(r, v.now),
            )
        })
        .collect();
    Node::new(
        "inflight",
        format!("{B}IN FLIGHT{R}{mark}  {colour}{seg}{R}"),
    )
    .kids(rows)
    .fold(R_INFLIGHT_FOLD)
}

/// One line for a running pass: the round, the phase, and in suites a bar of suites done of
/// total, the reds, and the time against the cap (yellow past the 12-minute goal, red past it).
const EPIC_BAR: usize = 14;

fn epic_bar(done: i64, total: i64) -> String {
    let filled = if total > 0 {
        ((EPIC_BAR as i64 * done + total / 2) / total) as usize
    } else {
        0
    };
    format!(
        "{GRN}{}{R}{D}{}{R}",
        "█".repeat(filled),
        "░".repeat(EPIC_BAR - filled)
    )
}

fn epic_counts(landed: i64, e: [(i64, &str); 4], total: i64) -> String {
    let mut parts = vec![format!("{B}{landed}/{total}{R} landed")];
    parts.extend(
        e.iter()
            .filter(|(n, _)| *n > 0)
            .map(|(n, l)| format!("{n} {l}")),
    );
    parts.join(" · ")
}

/// EPICS (per Ryan 2026-10-13): open epics by repo, each with its progress bar and, under it,
/// why its held members are held. Drawn only from the rollup the server sends with ops_recent.
fn epics_node(v: &View) -> Option<Node> {
    if v.epics.is_empty() {
        return None;
    }
    let mut repos: Vec<(String, Vec<&crate::lcview::EpicRow>)> = Vec::new();
    for e in &v.epics {
        let repo = if e.repo.is_empty() {
            "(no repo)".to_string()
        } else {
            e.repo.clone()
        };
        match repos.iter_mut().find(|(r, _)| *r == repo) {
            Some((_, list)) => list.push(e),
            None => repos.push((repo, vec![e])),
        }
    }
    let held = v.epics.iter().filter(|e| !e.holds.is_empty()).count();
    let kids = repos
        .into_iter()
        .map(|(repo, list)| {
            let sum =
                |f: fn(&crate::lcview::EpicRow) -> i64| list.iter().map(|e| f(e)).sum::<i64>();
            let (landed, total) = (sum(|e| e.landed), sum(|e| e.total()));
            let counts = [
                (sum(|e| e.certified), "certified"),
                (sum(|e| e.rework), "rework"),
                (sum(|e| e.building), "building"),
                (sum(|e| e.waiting), "waiting"),
            ];
            let key = format!("epics/{repo}");
            let epics = list
                .iter()
                .map(|e| {
                    let name = e.epic.strip_prefix(&format!("{repo} ")).unwrap_or(&e.epic);
                    let ekey = format!("{key}/{name}");
                    let line = format!(
                        "{:<24} {}  {}",
                        cut(name, 24),
                        epic_bar(e.landed, e.total()),
                        epic_counts(
                            e.landed,
                            [
                                (e.certified, "certified"),
                                (e.rework, "rework"),
                                (e.building, "building"),
                                (e.waiting, "waiting")
                            ],
                            e.total()
                        )
                    );
                    let holds = e.held_since.filter(|_| !e.holds.is_empty()).map(|since| {
                        let why = e
                            .holds
                            .iter()
                            .map(|h| format!("{} {}", h.n, h.label))
                            .collect::<Vec<_>>()
                            .join(" · ");
                        Node::new(
                            format!("{ekey}/held"),
                            format!("{YEL}held {}{R}: {why}", crate::lcview::age(v.now - since)),
                        )
                        .elide(R_EPIC_HOLDS)
                    });
                    Node::new(ekey, line).kids(holds.into_iter().collect())
                })
                .collect();
            Node::new(
                key,
                format!(
                    "{B}{:<26}{R} {}  {}",
                    cut(&repo, 26),
                    epic_bar(landed, total),
                    epic_counts(landed, counts, total)
                ),
            )
            .kids(epics)
            .fold(R_EPIC_FOLD)
        })
        .collect();
    let held = if held > 0 {
        format!(" · {YEL}{held} held{R}")
    } else {
        String::new()
    };
    Some(
        Node::new(
            "epics",
            format!("{B}EPICS{R}  {B}{}{R} open{held}", v.epics.len()),
        )
        .kids(kids),
    )
}

fn pass_line(p: &crate::lcview::PassProgress, now: i64) -> String {
    let head = format!("{CYN}⟳{R} {B}{}{R} pass {}", p.round, p.pass);
    match p.phase.as_str() {
        "fences" => format!(
            "{head} · fences on the merged head {D}{}m, outside the cap{R}",
            (now - p.build_started) / 60
        ),
        "build" => format!(
            "{head} · building {D}{}m, outside the cap{R}",
            (now - p.build_started) / 60
        ),
        _ => {
            let el = now - p.suites_started;
            let tc = if el > p.cap {
                RED
            } else if el > 720 {
                YEL
            } else {
                ""
            };
            let red = if p.red.is_empty() {
                "0 red".to_string()
            } else {
                format!("{RED}{} red{R}", p.red.len())
            };
            let bar = crate::lcview::bar20(p.done, p.total);
            if p.tests {
                let clock = if p.suites_started > 0 {
                    format!(" · {tc}{}m{:02}s of {}m{R}", el / 60, el % 60, p.cap / 60)
                } else {
                    String::new()
                };
                return format!(
                    "{head} · {} {bar} {}/{} tests · {red}{clock}",
                    p.phase, p.done, p.total
                );
            }
            format!(
                "{head} · suites {bar} {}/{} · {red} · {tc}{}m{:02}s of {}m{R}",
                p.done,
                p.total,
                el / 60,
                el % 60,
                p.cap / 60
            )
        }
    }
}

/// The current pass, as a subsection of ROUND, its bar on its own line so it shows without
/// opening anything (per Ryan 2026-10-09); its red suites are the children, open while it runs.
fn pass_node(p: &crate::lcview::PassProgress, now: i64) -> Node {
    let running = p.running(now);
    let bar = || {
        let el = if running {
            now - p.suites_started
        } else {
            p.updated_at - p.suites_started
        };
        let tc = if el > p.cap {
            RED
        } else if el > 720 {
            YEL
        } else {
            ""
        };
        let red = if p.red.is_empty() {
            "0 red".to_string()
        } else {
            format!("{RED}{} red{R}", p.red.len())
        };
        let bar = crate::lcview::bar20(p.done, p.total);
        if p.tests {
            let clock = if p.suites_started > 0 {
                format!(" · {tc}{}m{:02}s of {}m{R}", el / 60, el % 60, p.cap / 60)
            } else {
                String::new()
            };
            return format!("{bar} {}/{} tests · {red}{clock}", p.done, p.total);
        }
        format!(
            "{bar} {}/{} · {red} · {tc}{}m{:02}s of {}m{R}",
            p.done,
            p.total,
            el / 60,
            el % 60,
            p.cap / 60
        )
    };
    let head = match (running, p.phase.as_str()) {
        (true, "fences") => format!(
            "{B}pass {}{R} {CYN}fences{R} {D}on the merged head, {}m — outside the cap{R}",
            p.pass,
            (now - p.build_started) / 60
        ),
        (true, "build") => format!(
            "{B}pass {}{R} {CYN}building{R} {D}{}m — outside the cap{R}",
            p.pass,
            (now - p.build_started) / 60
        ),
        (true, _) => format!("{B}pass {}{R} {}", p.pass, bar()),
        (false, "done") => {
            let c = if p.verdict == "green" { GRN } else { RED };
            let tail = if p.suites_started > 0 {
                format!(" {}", bar())
            } else {
                String::new()
            };
            format!(
                "{B}pass {}{R} {c}{}{R}{tail} {D}{} ago{R}",
                p.pass,
                p.verdict,
                crate::lcview::age(now - p.updated_at)
            )
        }
        _ => format!(
            "{B}pass {}{R} {D}no word from the pass for {}{R}",
            p.pass,
            crate::lcview::age(now - p.updated_at)
        ),
    };
    let kids = p
        .red
        .iter()
        .map(|s| Node::new(format!("round/pass/{s}"), format!("{RED}{s}{R}")))
        .collect();
    let n = Node::new("round/pass", head).kids(kids);
    if running {
        n
    } else {
        n.closed()
    }
}

/// Visible width of a line, ignoring ANSI escapes.
pub(crate) fn visible_len(s: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c.is_ascii_alphabetic() {
                esc = false;
            }
        } else if c == '\x1b' {
            esc = true;
        } else {
            n += 1;
        }
    }
    n
}

/// Cut a line to `w` visible columns without breaking an escape, and reset attributes at the end.
pub fn clip(s: &str, w: usize) -> String {
    if visible_len(s) <= w {
        return format!("{s}{R}");
    }
    let mut out = String::new();
    let mut n = 0;
    let mut esc = false;
    for c in s.chars() {
        if esc {
            out.push(c);
            if c.is_ascii_alphabetic() {
                esc = false;
            }
            continue;
        }
        if c == '\x1b' {
            esc = true;
            out.push(c);
            continue;
        }
        if n + 1 >= w {
            out.push('…');
            break;
        }
        out.push(c);
        n += 1;
    }
    out.push_str(R);
    out
}

struct Flat {
    key: String,
    line: String,
    depth: usize,
    parent: Option<usize>,
    kids: Vec<usize>,
    elide: Option<u16>,
    fold: Option<u16>,
    auto_open: bool,
    open_line: Option<String>,
}

fn flatten(
    level: Vec<Node>,
    depth: usize,
    parent: Option<usize>,
    out: &mut Vec<Flat>,
) -> Vec<usize> {
    let mut ids = Vec::new();
    for n in level {
        let i = out.len();
        out.push(Flat {
            key: n.key,
            line: n.line,
            depth,
            parent,
            kids: Vec::new(),
            elide: n.elide,
            fold: n.fold,
            auto_open: n.auto_open,
            open_line: n.open_line,
        });
        let kids = flatten(n.kids, depth + 1, Some(i), out);
        out[i].kids = kids;
        ids.push(i);
    }
    ids
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    Hidden,
    Folded,
    Open,
}

fn walk(a: &[Flat], ids: &[usize], show: &[Show], out: &mut Vec<usize>) {
    for &i in ids {
        if show[i] == Show::Hidden {
            continue;
        }
        out.push(i);
        if show[i] == Show::Open {
            walk(a, &a[i].kids, show, out);
        }
    }
}

/// Lay the tree out into at most `h` rows of at most `w` columns.
pub fn layout(v: &View, ui: &Ui, w: usize, h: usize) -> Frame {
    let mut top = banner(v);
    // The group goes under the SPIRA line, which the narrowed view's own line precedes.
    let under = 1 + usize::from(v.narrowed.is_some());
    let mut a = Vec::new();
    let roots = flatten(tree_at(v, w.saturating_sub(10)), 0, None, &mut a);
    let n = a.len();
    let pinned: Vec<usize> = (0..n)
        .filter(|&i| a[i].key == "decide" || a[i].key.starts_with("decide/"))
        .collect();
    let mut pinned_rows = Vec::new();
    for &i in &pinned {
        pinned_rows.push((top.len(), a[i].key.clone()));
        top.push(format!("{}  {}", "  ".repeat(a[i].depth), a[i].line));
    }
    // Under an OPEN ancestor nothing is cut to save space, but a node whose detail is folded by
    // default (a transition's events, a bead's title) stays folded until opened itself.
    let forced: Vec<bool> = (0..n)
        .map(|i| {
            let mut p = a[i].parent;
            while let Some(j) = p {
                if ui.mode(&a[j].key) == Mode::Open {
                    return true;
                }
                p = a[j].parent;
            }
            false
        })
        .collect();
    let mut show: Vec<Show> = (0..n)
        .map(|i| match ui.mode(&a[i].key) {
            Mode::Collapsed => Show::Folded,
            Mode::Open => Show::Open,
            Mode::Auto if a[i].auto_open => Show::Open,
            Mode::Auto => Show::Folded,
        })
        .collect();
    let body_h = h.saturating_sub(top.len()).max(1);
    let visible = |show: &[Show]| {
        let mut out = Vec::new();
        walk(&a, &roots, show, &mut out);
        out.retain(|i| !pinned.contains(i));
        out
    };
    // AUTO cuts, cheapest first; within a rank the deepest and the last on screen go first.
    let mut cuts: Vec<(u16, usize, usize, bool)> = Vec::new();
    for (i, f) in a.iter().enumerate() {
        if ui.mode(&f.key) != Mode::Auto || forced[i] {
            continue;
        }
        if let Some(r) = f.fold {
            cuts.push((r, f.depth, i, false));
        }
        if let Some(r) = f.elide {
            cuts.push((r, f.depth, i, true));
        }
    }
    cuts.sort_by(|x, y| x.0.cmp(&y.0).then(y.1.cmp(&x.1)).then(y.2.cmp(&x.2)));
    for (_, _, i, elide) in cuts {
        if visible(&show).len() <= body_h {
            break;
        }
        if elide {
            show[i] = Show::Hidden;
        } else if show[i] == Show::Open {
            show[i] = Show::Folded;
        }
    }

    let vis = visible(&show);
    let index: HashMap<&str, usize> = a
        .iter()
        .enumerate()
        .map(|(i, f)| (f.key.as_str(), i))
        .collect();
    // The selection, or its nearest visible ancestor when AUTO removed it.
    let mut sel = index.get(ui.selected.as_str()).copied();
    while let Some(i) = sel {
        if vis.contains(&i) {
            break;
        }
        sel = a[i].parent;
    }
    let sel = sel.or_else(|| vis.first().copied());

    let mut body = Vec::new();
    let mut keys = Vec::new();
    let mut sel_row = 0;
    for &i in &vis {
        let f = &a[i];
        let marker = if f.kids.is_empty() {
            " "
        } else {
            match (ui.mode(&f.key), show[i]) {
                (Mode::Collapsed, _) => "▸",
                (Mode::Open, _) => "▼",
                (Mode::Auto, Show::Open) => "▿",
                _ => "▹",
            }
        };
        let hidden = match show[i] {
            Show::Open => f.kids.iter().filter(|&&k| show[k] == Show::Hidden).count(),
            _ => f.kids.len(),
        };
        let note = if hidden > 0 {
            format!(" {D}(+{hidden}){R}")
        } else {
            String::new()
        };
        let text = match (&f.open_line, show[i]) {
            (Some(l), Show::Open) => l,
            _ => &f.line,
        };
        let line = format!("{}{marker} {}{note}", "  ".repeat(f.depth), text);
        if Some(i) == sel {
            sel_row = body.len();
            body.push(format!("{REV}{}", clip(&line, w)));
        } else {
            body.push(line);
        }
        keys.push(f.key.clone());
    }
    // CAPACITY is the tree's first node and stays under the banner while the rest scrolls.
    let held = keys
        .iter()
        .take_while(|k| *k == "capacity" || k.starts_with("capacity/"))
        .count();
    let group: Vec<String> = body.drain(..held).collect();
    let group_keys: Vec<String> = keys[..held].to_vec();
    let body_h = h.saturating_sub(top.len() + held).max(1);
    for row in &mut pinned_rows {
        row.0 += held;
    }
    pinned_rows.splice(0..0, (0..held).map(|i| (under + i, group_keys[i].clone())));
    top.splice(under..under, group);
    // Still too tall (OPEN is never cut): a window that keeps the selection in view.
    let mut start = 0;
    if body.len() > body_h {
        let max_start = body.len() - body_h;
        start = match sel_row.checked_sub(held) {
            Some(row) => {
                let start = (row.saturating_sub(body_h / 3) + ui.scroll).min(max_start);
                start.min(row)
            }
            None => ui.scroll.min(max_start),
        };
    }
    let end = (start + body_h).min(body.len());
    let mut lines: Vec<String> = top.iter().map(|l| clip(l, w)).collect();
    let mut rows = pinned_rows;
    for (r, k) in (start..end).enumerate() {
        let text = if r == 0 && start > 0 {
            format!("{D}↑ {start} more above{R}")
        } else if k + 1 == end && end < body.len() {
            format!("{D}↓ {} more below{R}", body.len() - end)
        } else {
            rows.push((lines.len(), keys[held + k].clone()));
            body[k].clone()
        };
        lines.push(clip(&text, w));
    }
    lines.truncate(h);
    Frame {
        lines,
        rows,
        order: keys,
        nodes: vis
            .iter()
            .map(|&i| {
                (
                    a[i].key.clone(),
                    (!a[i].kids.is_empty(), show[i] == Show::Open),
                )
            })
            .collect(),
        all_keys: a.into_iter().map(|f| f.key).collect(),
    }
}

// ───────────────────────────── the web page: the same tree, as HTML

/// The `/lifecycle` page: the pane's own tree (`tree`) and banner, rendered as nested
/// collapsible sections, so the web and the pane cannot drift apart. Every node is drawn, with
/// its key as `data-key`. A section is open by default exactly where the pane's AUTO mode opens
/// it, and the viewer's own open/close choices are remembered per browser. The page refreshes
/// itself from `?fragment=1` every few seconds without losing them (per Ryan 2026-10-09: "a
/// web-based version of the same information ... the two don't fall out of sync", with test
/// progress and the interactive parts).
pub fn render_page(v: &View, stale: Option<i64>, poll_s: u64) -> String {
    format!(
        "<!doctype html><html lang=en><head><meta charset=utf-8><meta name=viewport content='width=device-width,initial-scale=1'>\
<title>Spira lifecycle</title><style>{PAGE_CSS}</style></head><body>\
<header id=banner>{}</header><nav><a href=/stuck>where work is stuck →</a> · <button id=reset type=button>reset open/closed</button></nav>\
<main id=tree>{}</main><script>const POLL_MS={};{PAGE_JS}</script></body></html>",
        banner_html(v, stale),
        tree_html(v),
        poll_s * 1000
    )
}

/// The two live parts of the page, for its poll: `{"banner": html, "tree": html}`.
pub fn render_fragment(v: &View, stale: Option<i64>) -> String {
    serde_json::json!({ "banner": banner_html(v, stale), "tree": tree_html(v) }).to_string()
}

fn banner_html(v: &View, stale: Option<i64>) -> String {
    let mut h: String = banner(v)
        .iter()
        .map(|l| format!("<div class=line>{}</div>", ansi_html(l)))
        .collect();
    if let Some(age_s) = stale {
        h.push_str(&format!(
            "<div class='line bad'>Snapshot is {} old — the pane's collector is not running.</div>",
            crate::lcview::age(age_s)
        ));
    }
    h
}

fn tree_html(v: &View) -> String {
    let mut h = String::new();
    for n in tree(v) {
        node_html(&n, &mut h);
    }
    h
}

fn node_html(n: &Node, h: &mut String) {
    let key = html_esc(&n.key);
    if n.kids.is_empty() {
        h.push_str(&format!(
            "<div class=leaf data-key=\"{key}\">{}</div>",
            ansi_html(&n.line)
        ));
        return;
    }
    let head = match &n.open_line {
        Some(o) => format!(
            "<span class=closed-line>{}</span><span class=open-line>{}</span>",
            ansi_html(&n.line),
            ansi_html(o)
        ),
        None => ansi_html(&n.line),
    };
    h.push_str(&format!(
        "<details data-key=\"{key}\"{}><summary>{head} <small class=count>({})</small></summary><div class=kids>",
        if n.auto_open { " open" } else { "" },
        n.kids.len()
    ));
    for k in &n.kids {
        node_html(k, h);
    }
    h.push_str("</div></details>");
}

fn html_esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A pane line as HTML: its ANSI styles become classes, the text is escaped, and every bead id
/// links to its `/beads/<id>` timeline.
/// A pane line without its ANSI styles, for tests that compare the page to the pane.
pub fn strip_for_test(s: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in s.chars() {
        if esc {
            if c.is_ascii_alphabetic() {
                esc = false;
            }
        } else if c == '\x1b' {
            esc = true;
        } else {
            out.push(c);
        }
    }
    out
}

pub fn ansi_html(s: &str) -> String {
    let mut out = String::new();
    let mut open = 0usize;
    let mut text = String::new();
    let mut chars = s.chars().peekable();
    let mut href: Option<String> = None;
    let flush = |text: &mut String, out: &mut String, in_link: bool| {
        if in_link {
            out.push_str(&html_esc(text));
        } else {
            out.push_str(&link_ids(&html_esc(text)));
        }
        text.clear();
    };
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&']') {
            chars.next();
            let mut body = String::new();
            while let Some(d) = chars.next() {
                if d == '\x07' {
                    break;
                }
                if d == '\x1b' {
                    if chars.peek() == Some(&'\\') {
                        chars.next();
                    }
                    break;
                }
                body.push(d);
            }
            let Some(rest) = body.strip_prefix("8;") else {
                continue;
            };
            flush(&mut text, &mut out, href.is_some());
            if href.take().is_some() {
                out.push_str("</a>");
            }
            let url = rest.split_once(';').map_or("", |(_, u)| u);
            if url.starts_with("http://") || url.starts_with("https://") || url.starts_with('/') {
                out.push_str(&format!(
                    "<a href=\"{}\">",
                    html_esc(url).replace('"', "&quot;")
                ));
                href = Some(url.to_string());
            }
        } else if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            let mut code = String::new();
            while let Some(&d) = chars.peek() {
                chars.next();
                if d == 'm' {
                    break;
                }
                code.push(d);
            }
            flush(&mut text, &mut out, href.is_some());
            let class = match code.as_str() {
                "0" | "" => {
                    out.push_str(&"</span>".repeat(open));
                    open = 0;
                    continue;
                }
                "1" => "b",
                "2" => "d",
                "7" => "rev",
                "31" => "red",
                "32" => "grn",
                "33" => "yel",
                "36" => "cyn",
                "38;5;30" => "teal",
                _ => continue,
            };
            out.push_str(&format!("<span class={class}>"));
            open += 1;
        } else {
            text.push(c);
        }
    }
    flush(&mut text, &mut out, href.is_some());
    if href.is_some() {
        out.push_str("</a>");
    }
    out.push_str(&"</span>".repeat(open));
    out
}

/// `sp-<id>` tokens in already-escaped text, as links to their timelines.
fn link_ids(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    while i < b.len() {
        let boundary =
            i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'/' || b[i - 1] == b'-');
        if boundary && s[i..].starts_with("sp-") {
            let mut j = i + 3;
            while j < b.len()
                && (b[j].is_ascii_lowercase() || b[j].is_ascii_digit() || b[j] == b'.')
            {
                j += 1;
            }
            while j > i + 3 && b[j - 1] == b'.' {
                j -= 1;
            }
            if j > i + 3 {
                let id = &s[i..j];
                out.push_str(&format!("<a href=/beads/{id}>{id}</a>"));
                i = j;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

const PAGE_CSS: &str = ":root{--bg:#fff;--fg:#111;--dim:#6b7280;--grn:#15803d;--yel:#b45309;--red:#b91c1c;--cyn:#0e7490;--teal:#0f766e;--line:#e5e7eb}\
@media (prefers-color-scheme:dark){:root{--bg:#0b0d10;--fg:#e5e7eb;--dim:#9ca3af;--grn:#4ade80;--yel:#fbbf24;--red:#f87171;--cyn:#22d3ee;--teal:#2dd4bf;--line:#1f2937}}\
body{background:var(--bg);color:var(--fg);font:13px/1.45 ui-monospace,SFMono-Regular,Menlo,monospace;margin:0;padding:0 16px 24px;max-width:1000px}\
header{position:sticky;top:0;background:var(--bg);padding:8px 0 6px;border-bottom:1px solid var(--line);z-index:1}\
nav{margin:6px 0 8px;font-size:12px}nav button{font:inherit;font-size:11px;background:none;color:var(--dim);border:1px solid var(--line);border-radius:4px;padding:1px 6px}\
.line,.leaf,summary{white-space:pre-wrap;word-break:break-word}summary{cursor:pointer;padding:2px 0}\
.kids{padding-left:1.2em;border-left:1px solid var(--line);margin-left:.3em}.leaf{padding:1px 0}\
.count{color:var(--dim)}details[open]>summary>.count{display:none}\
details:not([open])>summary>.open-line{display:none}details[open]>summary>.closed-line{display:none}\
a{color:inherit;text-decoration:underline dotted}.b{font-weight:bold}.d{color:var(--dim)}.red,.bad{color:var(--red)}.grn{color:var(--grn)}.yel{color:var(--yel)}.cyn{color:var(--cyn)}.teal{color:var(--teal)}\
.rev{background:var(--fg);color:var(--bg)}";

const PAGE_JS: &str = "const K='lcview-open';\
function load(){try{return JSON.parse(localStorage.getItem(K)||'{}')}catch(e){return {}}}\
function save(m){try{localStorage.setItem(K,JSON.stringify(m))}catch(e){}}\
function apply(){const m=load();document.querySelectorAll('details[data-key]').forEach(d=>{const k=d.dataset.key;if(k in m&&d.open!==m[k])d.open=m[k];});}\
document.addEventListener('toggle',e=>{const d=e.target;if(!d.dataset||!d.dataset.key)return;const m=load();m[d.dataset.key]=d.open;save(m);},true);\
document.getElementById('reset').onclick=()=>{save({});location.reload();};\
async function tick(){try{const r=await fetch(location.pathname+'?fragment=1',{cache:'no-store'});if(r.ok){const j=await r.json();\
document.getElementById('banner').innerHTML=j.banner;document.getElementById('tree').innerHTML=j.tree;apply();}}catch(e){}}\
apply();setInterval(tick,POLL_MS);";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcview::{RoundMember, RoundView, SmEdge, SmState};

    fn strip(s: &str) -> String {
        let mut out = String::new();
        let mut esc = false;
        for c in s.chars() {
            if esc {
                if c.is_ascii_alphabetic() {
                    esc = false;
                }
            } else if c == '\x1b' {
                esc = true;
            } else {
                out.push(c);
            }
        }
        out
    }

    #[test_id(tn7c4xd)]
    #[test]
    fn the_repositories_of_a_filling_landed_list_draw_one_quiet_line_and_no_red() {
        let snap = crate::lcview::Snapshot {
            repos: vec!["alpha".into()],
            landed_filling: Some("the landed list is filling: read 5 of 9 revisions".into()),
            ..Default::default()
        };
        let v = crate::lcview::view(&snap);
        let node = repos_node(&v).unwrap();
        let quiet: Vec<_> = node
            .kids
            .iter()
            .filter(|k| k.key.starts_with("repos/+quiet"))
            .collect();
        assert_eq!(quiet.len(), 1);
        assert!(quiet[0]
            .line
            .contains("done 1d, 7d: the landed list is filling: read 5 of 9"));
        assert!(!node
            .kids
            .iter()
            .any(|k| k.line.contains(RED) && k.line.contains("done")));
    }

    #[test_id(tr28bzw)]
    #[test]
    fn the_banner_shows_a_carried_read_with_its_age_and_no_source_failed() {
        let snap = crate::lcview::Snapshot {
            now: 1000,
            good_at: 960,
            ..Default::default()
        };
        let v = crate::lcview::view(&snap);
        let text = strip(&banner(&v).join("\n"));
        assert!(text.contains("read from 40s ago"), "{text}");
        assert!(!text.contains("source failed"), "{text}");
    }

    #[test_id(t2d68gd)]
    #[test]
    fn the_banner_names_the_sources_failing_now_and_never_a_published_total() {
        let old = serde_json::json!({"now":1,"release":"","world":"","base":"","rows":[],"meta":{},"on_base":{},"ceiling":0,"tails":{},"errors":[],"store_errors":[],"failures":2849});
        let s: crate::lcview::Snapshot = serde_json::from_value(old).unwrap();
        let f = crate::lcview::aged(s, 0, 2);
        let text = strip(&banner(&crate::lcview::view(&f)).join("\n"));
        assert!(
            !text.contains("2849") && !text.contains("failing"),
            "{text}"
        );
        let two = crate::lcview::Snapshot {
            failed: vec![
                "spira-lc list: exit 124".into(),
                "victorialogs: refused".into(),
            ],
            ..Default::default()
        };
        let text = strip(&banner(&crate::lcview::view(&two)).join("\n"));
        assert!(
            text.contains("2 sources failing: spira-lc list: exit 124 (+1 more)"),
            "{text}"
        );
    }

    fn st(name: &str, count: usize, rates: &[i64]) -> SmState {
        SmState {
            name: name.into(),
            count,
            edges: rates
                .iter()
                .enumerate()
                .map(|(k, &r)| SmEdge {
                    event: format!("ev{k}"),
                    events: vec![
                        (format!("ev{k}-a"), 2, "illegal".into()),
                        (format!("ev{k}-b"), 0, String::new()),
                    ],
                    to: format!("TO{k}"),
                    rate_1h: r,
                    main: false,
                })
                .collect(),
            ..Default::default()
        }
    }

    fn busy_view() -> View {
        let item = |id: &str| Item {
            id: id.into(),
            prio: "P1".into(),
            title: format!("title of {id}"),
            who: "galar".into(),
            age: "5m".into(),
            persona: "builder".into(),
            out: vec!["▸ cargo test".into(), "▸ git commit".into()],
            ..Default::default()
        };
        View {
            clock: "16:00Z".into(),
            ceiling: 6,
            round: Some(RoundView {
                name: "r-auto-96".into(),
                state: "OPEN".into(),
                age: "13m".into(),
                live: true,
                passes: 2,
                ejected: vec!["sp-x".into()],
                members: (0..4)
                    .map(|k| RoundMember {
                        id: format!("sp-m{k}"),
                        prio: "P1".into(),
                        title: "member".into(),
                        ejects: k,
                        ..Default::default()
                    })
                    .collect(),
                staged: Vec::new(),
            }),
            now_items: (0..3).map(|k| item(&format!("sp-w{k}"))).collect(),
            machine: vec![
                st("OPEN", 4, &[0]),
                st("READY", 10, &[3, 0]),
                st("WORKING", 2, &[6, 0, 0]),
                st("SUBMITTED", 0, &[0, 0]),
                st("CERTIFIED", 0, &[0]),
                st("IN_DELIVERY", 4, &[6, 1]),
                st("LANDED", 106, &[]),
                st("REWORK", 1, &[5]),
            ],
            next: (0..12).map(|k| item(&format!("sp-n{k}"))).collect(),
            next_count: 12,
            recent: (0..10).map(|k| item(&format!("sp-r{k}"))).collect(),
            rework_items: (0..5).map(|k| item(&format!("sp-k{k}"))).collect(),
            ..Default::default()
        }
    }

    fn text(f: &Frame) -> Vec<String> {
        f.lines.iter().map(|l| strip(l)).collect()
    }

    fn has(t: &[String], s: &str) -> bool {
        t.iter().any(|l| l.contains(s))
    }

    fn state_line(t: &[String], name: &str) -> bool {
        t.iter().any(|l| {
            l.trim_start()
                .trim_start_matches(['▿', '▹', '▸', '▼', ' '])
                .starts_with(name)
        })
    }

    fn epics_view() -> View {
        use crate::lcview::{EpicHold, EpicRow};
        let e = |repo: &str, epic: &str, c: [i64; 5], held: Option<i64>, holds: &[(&str, i64)]| {
            EpicRow {
                repo: repo.into(),
                epic: epic.into(),
                landed: c[0],
                certified: c[1],
                rework: c[2],
                building: c[3],
                waiting: c[4],
                held_since: held,
                holds: holds
                    .iter()
                    .map(|(l, n)| EpicHold {
                        label: (*l).into(),
                        n: *n,
                    })
                    .collect(),
            }
        };
        let mut v = busy_view();
        v.now = 100_000;
        v.epics = vec![
            e(
                "",
                "round EC2 spill",
                [3, 0, 0, 0, 1],
                Some(100_000 - 8 * 3600),
                &[("not dispatchable to dwarves", 1)],
            ),
            e(
                "deckdumpster",
                "deckdumpster lakehouse",
                [0, 3, 1, 0, 11],
                Some(100_000 - 9 * 3600),
                &[("Ryan's ruling", 4)],
            ),
            e(
                "deckdumpster",
                "deckdumpster multi-tenancy",
                [2, 4, 5, 0, 3],
                Some(100_000 - 9 * 3600),
                &[
                    ("stacked on sp-t5980r", 8),
                    ("prod cutover runbook", 1),
                    ("suspect in the deckdumpster UI-tier DB hang", 1),
                ],
            ),
            e("ephemeral-ci", "Nix phase", [0, 0, 0, 1, 0], None, &[]),
        ];
        v
    }

    const NOW: i64 = 1_000_000;

    fn live_account() -> AccountUsage {
        AccountUsage {
            name: "builder".into(),
            five_hour: UsageWindow::default(),
            seven_day: UsageWindow {
                pct: Some(13),
                resets_at: Some(NOW + 8_970 * 60),
            },
            full: FullAt::At(NOW + 101_000),
            observed_at: Some(NOW),
            failed: false,
            kind: "Claude".into(),
            out: false,
            no_usage: false,
            costs: String::new(),
        }
    }

    fn rows(v: &View) -> Vec<String> {
        fn walk(n: &Node, out: &mut Vec<String>) {
            if n.kids.is_empty() {
                out.push(n.line.clone());
            }
            n.kids.iter().for_each(|k| walk(k, out));
        }
        let mut out = Vec::new();
        capacity_node(v).kids.iter().for_each(|k| walk(k, &mut out));
        out
    }

    fn week_view(accounts: Vec<AccountUsage>) -> View {
        let read = crate::lcview::view(&crate::lcview::Snapshot {
            now: NOW,
            accounts,
            ..Default::default()
        });
        View {
            now: NOW,
            accounts: read.accounts,
            ..busy_view()
        }
    }

    fn week_frame(v: &View) -> Vec<String> {
        let t = text(&layout(v, &Ui::default(), 84, 40));
        assert!(t.iter().all(|l| l.chars().count() <= 84), "{t:#?}");
        t
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tv2e4ex)]
    #[test]
    fn the_week_line_is_the_window_alone() {
        let lines = rows(&week_view(vec![live_account()]));
        assert_eq!(lines.len(), 1, "{lines:#?}");
        assert_eq!(
            strip(&lines[0]),
            "Claude builder 7d 87% left resets Sun 11:16 · full in 1d"
        );
        let frame = week_frame(&week_view(vec![live_account()]));
        assert!(
            frame[1].contains("CAPACITY  1 in rotation · 0 out · tightest Claude builder 87% left"),
            "{frame:#?}"
        );
        assert!(frame[2].contains("7d 87% left"), "{frame:#?}");
    }

    // covers: UC-cockpit-observability-52
    #[test_id(ta2g07j)]
    #[test]
    fn every_roster_account_has_its_own_line_with_pacific_reset_times_and_age() {
        // 2027-01-15 10:00 Pacific, a Friday.
        let now: i64 = 1_800_000_000 + 10 * 3600;
        let window = |pct: i64, reset: i64| serde_json::json!({"pct": pct, "resets_at": reset});
        let none = serde_json::json!({"pct": null, "resets_at": null});
        let snap: crate::lcview::Snapshot = serde_json::from_value(serde_json::json!({
            "now": now, "release": "", "world": "", "base": "", "rows": [], "meta": {},
            "on_base": {}, "ceiling": 0, "tails": {}, "errors": [],
            "accounts": [
                {"name": "builder", "kind": "Claude", "five_hour": window(40, now + 3 * 3600),
                 "seven_day": window(99, now + 2 * 86_400 + 11 * 3600),
                 "full": "Unknown", "observed_at": now - 180},
                {"name": "builder2", "kind": "Claude", "five_hour": none,
                 "seven_day": window(93, now + 20 * 3600),
                 "full": "NotBeforeReset", "observed_at": now - 3600},
                {"name": "builder3", "kind": "Claude", "five_hour": none, "seven_day": none,
                 "full": "Unknown", "observed_at": null},
            ],
        }))
        .unwrap();
        let lines = rows(&crate::lcview::view(&snap));
        assert!(lines.iter().all(|l| visible_len(l) <= 78), "{lines:#?}");
        let lines: Vec<String> = lines.iter().map(|l| strip(l)).collect();
        assert_eq!(lines.len(), 3, "{lines:#?}");
        for want in [
            "Claude builder ",
            "5h 60% left resets 13:00",
            "7d 1% left resets Sun 21:00",
        ] {
            assert!(lines[0].contains(want), "{want}: {lines:#?}");
        }
        assert!(
            !lines[0].contains("ago") && !lines[0].contains("full in"),
            "fresh reading omits age and unknown estimate: {lines:#?}"
        );
        for want in [
            "Claude builder2 ",
            "7d 7% left resets Sat 06:00",
            "(60m ago)",
        ] {
            assert!(lines[1].contains(want), "{want}: {lines:#?}");
        }
        assert!(!lines[1].contains("5h"), "{lines:#?}");
        assert_eq!(lines[2], "Claude builder3 usage not read yet", "{lines:#?}");
    }

    // covers: UC-cockpit-observability-52
    #[test_id(t25vikt)]
    #[test]
    fn a_document_without_the_week_reads_unknown_never_zero() {
        let old = serde_json::json!({"now":NOW,"release":"","world":"","base":"","rows":[],"meta":{},"on_base":{},"ceiling":0,"tails":{},"errors":[]});
        let snap: crate::lcview::Snapshot = serde_json::from_value(old).unwrap();
        let t = text(&layout(&crate::lcview::view(&snap), &Ui::default(), 84, 40));
        assert!(t[1].ends_with("CAPACITY  ? sign-in list unread"), "{t:#?}");
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tqra3ov)]
    #[test]
    fn the_collectors_unknown_and_not_before_reset_answers_reach_the_week_line() {
        let read = |env: &str| {
            let env = format!(
                "SP_RATELIM_N='1'\nSP_RATELIM0_NAME='builder'\nSP_RATELIM0_KIND='Claude'\n{env}"
            );
            let env = crate::health::model::Snapshot::parse(&env);
            strip(&rows(&week_view(AccountUsage::roster_from_cockpit_env(&env)))[0])
        };
        let observed = format!("SP_RATELIM0_AGE='{NOW}'\n");
        let unread = read("SP_RATELIM0_7D_PCT='?'\nSP_RATELIM0_7D_ETA='?'\nSP_RATELIM0_7D_MIN='?'\nSP_RATELIM0_AGE='?'\n");
        assert_eq!(unread, "Claude builder usage not read yet");
        let holds = read(&format!(
            "SP_RATELIM0_7D_PCT='13'\nSP_RATELIM0_7D_ETA='-'\nSP_RATELIM0_7D_MIN='{}'\n{observed}",
            NOW + 8_970 * 60
        ));
        assert!(
            holds.contains("7d 87% left resets Sun 11:16 · not full before reset"),
            "{holds}"
        );
        let full = read(&format!(
            "SP_RATELIM0_7D_PCT='100'\nSP_RATELIM0_7D_ETA='0'\n{observed}"
        ));
        assert!(full.contains("7d 0% left resets ? · FULL"), "{full}");
        let eta = read(&format!(
            "SP_RATELIM0_7D_PCT='23'\nSP_RATELIM0_7D_ETA='{}'\n{observed}",
            18 * 3600 + 5 * 60
        ));
        assert!(
            eta.contains("7d 77% left resets ? · full in 18h")
                && !eta.contains('~')
                && !eta.contains("18h5m"),
            "{eta}"
        );
        for (secs, want) in [
            (20, "full in <1m"),
            (45 * 60, "full in 45m"),
            (59 * 60 + 30, "full in 1h"),
            (18 * 3600 + 5 * 60, "full in 18h"),
            (18 * 3600 + 40 * 60, "full in 19h"),
            (23 * 3600 + 30 * 60, "full in 1d"),
            (36 * 3600, "full in 2d"),
        ] {
            assert_eq!(
                full_in_text(FullAt::At(NOW + secs), NOW).as_deref(),
                Some(want),
                "{secs}"
            );
        }
        assert_eq!(full_in_text(FullAt::Unknown, NOW), None);
        let slope = read(&format!(
            "SP_RATELIM0_7D_PCT='13'\nSP_RATELIM0_7D_ETA='?'\n{observed}"
        ));
        assert!(
            slope.contains("7d 87% left") && !slope.contains("full in"),
            "{slope}"
        );
        let failed = read(&format!(
            "SP_RATELIM0_7D_PCT='13'\nSP_RATELIM0_7D_ETA='?'\nSP_RATELIM0_FAILED='1'\n{observed}"
        ));
        assert!(
            failed.contains("7d 87% left") && failed.contains("read failed"),
            "{failed}"
        );
        assert!(!slope.contains("read failed"), "{slope}");
        let unrostered = crate::health::model::Snapshot::parse("SP_RATELIM_N='?'\n");
        let none = week_view(AccountUsage::roster_from_cockpit_env(&unrostered));
        assert!(week_frame(&none)[1].contains("CAPACITY  ?"));
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tebo637)]
    #[test]
    fn a_reading_as_old_as_the_health_panes_stale_bound_carries_its_age() {
        let aged = |secs: i64| {
            strip(
                &rows(&week_view(vec![AccountUsage {
                    observed_at: Some(NOW - secs),
                    ..live_account()
                }]))[0],
            )
        };
        assert!(
            aged(3600).contains("full in 1d (60m ago)"),
            "{}",
            aged(3600)
        );
        let bound = crate::health::sections::RATELIM_STALE_SECS;
        assert!(aged(bound).contains("(15m ago)") && !aged(bound - 1).contains("ago"));
    }

    // covers: UC-cockpit-observability-52
    #[test_id(t3cd7u7)]
    #[test]
    fn the_week_is_coloured_by_the_health_bands() {
        let line = |p: i64| {
            rows(&week_view(vec![AccountUsage {
                seven_day: UsageWindow {
                    pct: Some(p),
                    ..live_account().seven_day
                },
                ..live_account()
            }]))[0]
                .clone()
        };
        for (p, colour) in [(69, GRN), (70, YEL), (89, YEL), (90, RED)] {
            let left = 100 - p;
            assert!(
                line(p).starts_with(&format!("Claude builder 7d {colour}{left}% left")),
                "{p}: {:?}",
                line(p)
            );
        }
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tmfqcc1)]
    #[test]
    fn the_longest_week_line_still_fits_84_columns_with_every_reading_on_it() {
        let day = 23 * 3600 + 59 * 60;
        let window = UsageWindow {
            pct: Some(0),
            resets_at: Some(NOW + day),
        };
        for name in ["builder3", "a-config-directory-with-a-long-name"] {
            for full in [
                FullAt::At(NOW + day),
                FullAt::Full,
                FullAt::NotBeforeReset,
                FullAt::Unknown,
            ] {
                let account = AccountUsage {
                    name: name.into(),
                    five_hour: window,
                    seven_day: window,
                    full,
                    observed_at: Some(NOW - 99_999 * 60),
                    ..live_account()
                };
                let line = strip(&rows(&week_view(vec![account]))[0]);
                assert!(line.chars().count() <= 78, "{line}");
                assert!(
                    line.contains("5h 100% left")
                        && line.contains("7d 100% left")
                        && line.matches("Tue 05:45").count() == 2
                        && line.contains("(99999m"),
                    "{line}"
                );
            }
        }
    }

    #[test_id(tuq0001)]
    #[test]
    fn a_used_up_account_says_so_and_when_its_probe_is_due() {
        let used = AccountUsage {
            five_hour: UsageWindow {
                pct: Some(100),
                resets_at: Some(NOW + 3_600),
            },
            no_usage: true,
            ..live_account()
        };
        let line = account_line(&used, NOW, true);
        let probe = pacific_clock(NOW + 3_600, NOW).unwrap();
        assert!(
            line.contains("USED UP") && line.contains(&format!("probe {probe}")),
            "{line}"
        );
        assert!(!account_line(&live_account(), NOW, true).contains("USED UP"));
    }

    // covers: UC-cockpit-observability-52
    #[test_id(tcapgrp)]
    #[test]
    fn capacity_groups_by_kind_says_each_state_apart_and_folds_to_figures() {
        let sign_in = |kind: &str, name: &str| AccountUsage {
            kind: kind.into(),
            name: name.into(),
            ..Default::default()
        };
        let v = week_view(vec![
            live_account(),
            AccountUsage {
                name: "builder2".into(),
                seven_day: UsageWindow {
                    pct: Some(94),
                    ..live_account().seven_day
                },
                ..live_account()
            },
            AccountUsage {
                name: "gone".into(),
                out: true,
                seven_day: UsageWindow {
                    pct: Some(100),
                    ..live_account().seven_day
                },
                ..live_account()
            },
            AccountUsage {
                no_usage: true,
                ..sign_in("Gemini", "agy-home")
            },
            sign_in("later", "new-home"),
            AccountUsage {
                failed: true,
                ..sign_in("later", "broken")
            },
        ]);
        let frame = |ui: &Ui| text(&layout(&v, ui, 100, 200));
        let open = frame(&Ui::default());
        let head = "CAPACITY  5 in rotation · 1 out · tightest Claude builder2 6% left of 7d";
        assert!(open[1].contains(head), "{open:#?}");
        for want in [
            "Claude  2 in rotation · 1 out",
            "Gemini  1 in rotation · 0 out",
            "later  2 in rotation · 0 out",
            "gone OUT of rotation",
            "agy-home reports no usage",
            "new-home usage not read yet",
            "broken last usage read failed",
        ] {
            assert!(has(&open, want), "{want}: {open:#?}");
        }
        for forbid in [
            "Claude builder ",
            "Claude gone",
            "Gemini agy-home",
            "later new-home",
            "later broken",
        ] {
            assert!(!has(&open, forbid), "repeated kind {forbid}: {open:#?}");
        }
        let short = text(&layout(&v, &Ui::default(), 100, 8));
        assert!(
            short
                .iter()
                .any(|l| l.contains("agy-home reports no usage")),
            "a short pane never folds it: {short:#?}"
        );
        let mut ui = Ui::default();
        ui.set("capacity", Mode::Collapsed);
        let shut = frame(&ui);
        assert!(
            shut[1].contains("▸ ") && shut[1].contains(head),
            "{shut:#?}"
        );
        assert!(!has(&shut, "Gemini"), "{shut:#?}");
        assert!(shut[2].contains("WAITING ON YOU"), "{shut:#?}");
        assert_eq!(
            layout(&v, &ui, 100, 200).rows[0],
            (1, "capacity".to_string()),
            "the group takes clicks and keys"
        );
        let narrowed = View {
            narrowed: Some("alpha".into()),
            ..v.clone()
        };
        let f = layout(&narrowed, &ui, 120, 200);
        let lines = text(&f);
        assert!(lines[1].starts_with("SPIRA"), "{lines:#?}");
        assert!(lines[2].contains("CAPACITY [all repos]"), "{lines:#?}");
        assert_eq!(f.rows[0], (2, "capacity".to_string()));
        let one_kind = capacity_node(&week_view(vec![live_account()]));
        assert_eq!(one_kind.kids[0].key, "capacity/0", "no kind level");
        assert!(
            strip(&one_kind.kids[0].line).starts_with("Claude builder "),
            "single kind keeps its kind: {}",
            strip(&one_kind.kids[0].line)
        );
    }

    #[test_id(tm5asba)]
    #[test]
    fn epics_sit_under_round_with_each_repo_expanding_to_its_epics_and_why_they_are_held() {
        let t = text(&layout(&epics_view(), &Ui::default(), 120, 81));
        let at = |needle: &str| {
            t.iter()
                .position(|l| l.contains(needle))
                .unwrap_or_else(|| panic!("{needle} missing: {t:#?}"))
        };
        assert!(
            at("ROUND") < at("EPICS") && at("EPICS") < at("sp-w0"),
            "EPICS is right after ROUND, before NOW: {t:#?}"
        );
        assert!(has(&t, "EPICS  4 open · 3 held"), "{t:#?}");
        assert!(
            has(&t, "2/29 landed") && has(&t, "7 certified · 6 rework · 14 waiting"),
            "the repo line sums its epics: {t:#?}"
        );
        let mt = &t[at("multi-tenancy")];
        assert!(
            !mt.contains("deckdumpster multi-tenancy")
                && mt.contains("2/14 landed · 4 certified · 5 rework · 3 waiting"),
            "the repo prefix is dropped under its repo: {mt}"
        );
        assert!(at("deckdumpster") < at("lakehouse") && at("lakehouse") < at("multi-tenancy"));
        assert!(has(&t, "held 9h: 8 stacked on sp-t5980r · 1 prod cutover runbook · 1 suspect in the deckdumpster UI-tier DB hang"), "the hold line is whole at 120 columns: {t:#?}");
        assert!(has(&t, "(no repo)") && has(&t, "round EC2 spill"), "{t:#?}");
        assert!(
            !t.iter()
                .any(|l| l.contains("Nix phase") && l.contains("held")),
            "an epic with no hold has no hold line"
        );
    }

    #[test_id(tndtvqz)]
    #[test]
    fn a_70x50_pane_with_epics_still_shows_round_and_every_dwarf_and_never_wraps() {
        let t = text(&layout(&epics_view(), &Ui::default(), 70, 50));
        assert!(
            t.len() <= 50 && t.iter().all(|l| l.chars().count() <= 70),
            "{t:#?}"
        );
        assert!(has(&t, "r-auto-96") && has(&t, "EPICS"), "{t:#?}");
        for k in 0..3 {
            assert!(
                has(&t, &format!("sp-w{k}")),
                "dwarf sp-w{k} missing: {t:#?}"
            );
        }
    }

    #[test_id(txqx777)]
    #[test]
    fn no_open_epics_draws_no_epics_section() {
        assert!(!has(
            &text(&layout(&busy_view(), &Ui::default(), 120, 81)),
            "EPICS"
        ));
    }

    #[test_id(tjp2rcm)]
    #[test]
    fn the_web_page_draws_the_same_epics_tree() {
        let page = render_page(&epics_view(), None, 10);
        assert!(
            page.contains("data-key=\"epics/deckdumpster/multi-tenancy\""),
            "the page carries the epic nodes"
        );
        assert!(
            page.contains("stacked on") && page.contains("sp-t5980r"),
            "the hold line is on the page"
        );
    }

    fn repo_view() -> View {
        let it = |id: &str, repo: &str| Item {
            id: id.into(),
            prio: "P1".into(),
            title: format!("title of {id}"),
            repo: repo.into(),
            age: "5m".into(),
            who: "galar".into(),
            persona: "builder".into(),
            note: "n".into(),
            ..Default::default()
        };
        let mut v = busy_view();
        let repos = [
            ("sp-c1", "cubby"),
            ("sp-s1", "spira"),
            ("sp-d1", "deckdumpster"),
            ("sp-u1", ""),
        ];
        let items = |_: ()| repos.iter().map(|(i, r)| it(i, r)).collect::<Vec<_>>();
        v.decide = items(())
            .into_iter()
            .map(|i| Item {
                work_bead: format!("work-of-{}", i.id),
                ..i
            })
            .collect();
        v.now_items = items(());
        v.next = items(());
        v.blocked = items(());
        v.recent = items(());
        v.round.as_mut().unwrap().members = repos
            .iter()
            .map(|(i, r)| RoundMember {
                id: (*i).into(),
                repo: (*r).into(),
                prio: "P1".into(),
                title: format!("title of {i}"),
                ejects: 0,
            })
            .collect();
        v.machine = vec![SmState {
            name: "READY".into(),
            count: 4,
            beads: items(()),
            ..Default::default()
        }];
        v
    }

    fn tagged(line: &str, prio: &str, repo: &str, title: &str) -> bool {
        let want = format!("{prio} {TEAL}{repo}{R} ");
        line.find(&want)
            .is_some_and(|i| line[i + want.len()..].contains(title))
    }

    #[test_id(tb6f0mu)]
    #[test]
    fn every_bead_row_in_the_tree_carries_its_repo_tag_between_priority_and_title() {
        fn walk(n: &[Node], out: &mut Vec<(String, String)>) {
            for x in n {
                out.push((x.key.clone(), x.line.clone()));
                walk(&x.kids, out);
            }
        }
        let mut rows = Vec::new();
        walk(&tree(&repo_view()), &mut rows);
        for (prefix, has_prio) in [
            ("round/", true),
            ("now/", true),
            ("state/READY/", true),
            ("blocked/", true),
        ] {
            for (id, repo) in [
                ("sp-c1", "cubby"),
                ("sp-s1", "spira"),
                ("sp-d1", "deckdumpster"),
                ("sp-u1", "?"),
            ] {
                let line = rows
                    .iter()
                    .find(|(k, _)| k == &format!("{prefix}{id}"))
                    .unwrap_or_else(|| panic!("{prefix}{id}: {rows:#?}"))
                    .1
                    .clone();
                assert!(
                    has_prio && tagged(&line, "P1", repo, &format!("title of {id}")),
                    "{prefix}{id}: {line:?}"
                );
            }
        }
        for (id, repo) in [("sp-c1", "cubby"), ("sp-u1", "?")] {
            let line = &rows
                .iter()
                .find(|(k, _)| k == &format!("decide/{id}"))
                .unwrap()
                .1;
            assert!(
                line.contains(&format!("{TEAL}{repo}{R} title of {id}")),
                "{line:?}"
            );
        }
        let page = render_page(&repo_view(), None, 5);
        assert!(
            page.contains("<span class=teal>deckdumpster</span>"),
            "the page paints the tag"
        );
    }

    #[test_id(tnq78cm)]
    #[test]
    fn an_ask_about_no_work_bead_has_no_repo_tag_in_the_tree() {
        let mut v = repo_view();
        v.decide = vec![Item {
            id: "sp-loose".into(),
            title: "loose ask".into(),
            age: "1m".into(),
            ..Default::default()
        }];
        let mut lines = Vec::new();
        fn walk(n: &[Node], out: &mut Vec<String>) {
            for x in n {
                out.push(x.line.clone());
                walk(&x.kids, out);
            }
        }
        walk(&tree(&v), &mut lines);
        let line = lines
            .iter()
            .find(|l| l.contains("loose ask"))
            .expect("the ask is listed");
        assert!(!line.contains('?') && !line.contains(TEAL), "{line:?}");
    }

    #[test_id(twmphl0)]
    #[test]
    fn a_later_session_total_reaches_the_pane_head_line_and_the_page() {
        let mut r = crate::lcview::Row {
            id: "sp-w".into(),
            state: "WORKING".into(),
            since: 100_000 - 12420,
            holder: Some("dwarf-dvalin@111.5".into()),
            builder_claims: 2,
            worked_s: 17580,
            ..Default::default()
        };
        r.updated_at = r.since;
        let snap = crate::lcview::Snapshot {
            now: 100_000,
            rows: vec![r],
            live: Some(vec![crate::lcview::LiveDwarf {
                unit: "spira-dwarf-builder-1.service".into(),
                pid: 111,
                started: 100_000 - 12420,
                phase: "session".into(),
            }]),
            ..Default::default()
        };
        let v = crate::lcview::view(&snap);
        fn lines(n: &Node, out: &mut Vec<String>) {
            out.push(strip(&n.line));
            n.kids.iter().for_each(|k| lines(k, out));
        }
        let mut heads = Vec::new();
        tree(&v).iter().for_each(|n| lines(n, &mut heads));
        assert!(
            heads.iter().any(|l| l.contains("3h27 · total 8h20 ×2")),
            "{heads:#?}"
        );
        assert!(render_page(&v, None, 5).contains("3h27 · total 8h20 ×2"));
    }

    #[test_id(ttq0amz)]
    #[test]
    fn the_lc_view_text_render_tags_next_blocked_and_recent_rows() {
        let out = crate::lcview::render(&repo_view(), 120).join("\n");
        for (id, repo) in [
            ("sp-c1", "cubby"),
            ("sp-d1", "deckdumpster"),
            ("sp-u1", "?"),
        ] {
            let tag = format!("{TEAL}{repo}{R} title of {id}");
            assert!(out.matches(&tag).count() >= 3, "{id}: {out}");
        }
    }

    #[test_id(typjelp)]
    #[test]
    fn a_70x50_pane_shows_round_and_every_dwarf_and_never_wraps() {
        let t = text(&layout(&busy_view(), &Ui::default(), 70, 50));
        assert!(t.len() <= 50, "{} rows", t.len());
        assert!(t.iter().all(|l| l.chars().count() <= 70), "{t:#?}");
        assert!(has(&t, "r-auto-96") && has(&t, "pass 2"), "{t:#?}");
        for k in 0..3 {
            assert!(
                has(&t, &format!("sp-w{k}")),
                "dwarf sp-w{k} missing: {t:#?}"
            );
        }
        assert!(has(&t, "STATES"));
    }

    #[test_id(tvw537z)]
    #[test]
    fn a_120x81_pane_fits_and_keeps_more_than_a_70x50_one() {
        let v = busy_view();
        let big = text(&layout(&v, &Ui::default(), 120, 81));
        let small = text(&layout(&v, &Ui::default(), 70, 50));
        assert!(
            big.len() <= 81 && big.iter().all(|l| l.chars().count() <= 120),
            "{big:#?}"
        );
        assert!(
            big.len() > small.len(),
            "the taller pane shows more: {} vs {}",
            big.len(),
            small.len()
        );
        assert!(
            state_line(&big, "SUBMITTED"),
            "room for empty states at 81 rows: {big:#?}"
        );
    }

    #[test_id(tndc7qn)]
    #[test]
    fn a_pane_shorter_than_the_essentials_still_fits_exactly() {
        let t = text(&layout(&busy_view(), &Ui::default(), 70, 12));
        assert_eq!(t.len(), 12, "{t:#?}");
        assert!(t[0].contains("SPIRA"));
    }

    #[test_id(t93n2lb)]
    #[test]
    fn idle_transitions_go_before_empty_states() {
        let v = busy_view();
        let mut saw_idle_gone_states_kept = false;
        for h in (20..=120).rev() {
            let t = text(&layout(&v, &Ui::default(), 80, h));
            let idle = t.iter().any(|l| l.trim_end().ends_with(" 0/h"));
            let empty_state = state_line(&t, "SUBMITTED");
            assert!(
                !(idle && !empty_state),
                "an empty state went while an idle transition stayed (h={h}): {t:#?}"
            );
            saw_idle_gone_states_kept |= !idle && empty_state;
        }
        assert!(
            saw_idle_gone_states_kept,
            "some height shows empty states without idle transitions"
        );
    }

    #[test_id(t5omof8)]
    #[test]
    fn an_elided_state_comes_back_once_it_is_not_empty() {
        let mut v = busy_view();
        assert!(
            !state_line(&text(&layout(&v, &Ui::default(), 70, 30)), "SUBMITTED"),
            "elided while empty on a short pane"
        );
        v.machine
            .iter_mut()
            .find(|s| s.name == "SUBMITTED")
            .unwrap()
            .count = 3;
        let t = text(&layout(&v, &Ui::default(), 70, 30));
        assert!(state_line(&t, "SUBMITTED"), "{t:#?}");
    }

    #[test_id(tmdpokl)]
    #[test]
    fn one_state_collapses_while_its_siblings_stay_auto() {
        let v = busy_view();
        let mut ui = Ui::default();
        ui.set("state/WORKING", Mode::Collapsed);
        let t = text(&layout(&v, &ui, 100, 200));
        assert!(
            t.iter()
                .any(|l| l.contains("▸ WORKING") && l.contains("(+3)")),
            "{t:#?}"
        );
        assert!(
            !has(&t, "ev2 ▶ TO2"),
            "WORKING is the only state with a third move, and it is collapsed: {t:#?}"
        );
        assert!(
            has(&t, "ev1 ▶ TO1"),
            "the other states' moves still show: {t:#?}"
        );
    }

    #[test_id(tuhmmoz)]
    #[test]
    fn a_transition_opens_inside_an_auto_state() {
        let v = busy_view();
        let mut ui = Ui::default();
        assert!(
            !has(&text(&layout(&v, &ui, 100, 200)), "event ev0-a"),
            "transitions start folded"
        );
        ui.set("state/READY/TO0", Mode::Open);
        let t = text(&layout(&v, &ui, 100, 200));
        assert!(has(&t, "event ev0-a") && has(&t, "refused 2/h"), "{t:#?}");
        assert_eq!(
            t.iter().filter(|l| l.contains("event ev0-a")).count(),
            1,
            "only READY's transition opened"
        );
    }

    #[test_id(t48y24s)]
    #[test]
    fn a_states_beads_fold_under_it_and_show_when_it_is_opened() {
        let mut v = busy_view();
        let item = |id: &str| Item {
            id: id.into(),
            prio: "P1".into(),
            title: format!("t {id}"),
            age: "3m".into(),
            ..Default::default()
        };
        v.machine
            .iter_mut()
            .find(|s| s.name == "SUBMITTED")
            .unwrap()
            .beads = (0..8).map(|k| item(&format!("sp-sub{k}"))).collect();
        v.machine
            .iter_mut()
            .find(|s| s.name == "SUBMITTED")
            .unwrap()
            .count = 8;
        let mut saw_three = false;
        for h in (12..=120).rev() {
            let t = text(&layout(&v, &Ui::default(), 80, h));
            let idle = t.iter().any(|l| l.trim_end().ends_with(" 0/h"));
            let (first, fourth) = (has(&t, "sp-sub0"), has(&t, "sp-sub3"));
            assert!(
                !(idle && !fourth && state_line(&t, "SUBMITTED")),
                "a bead went before an idle transition (h={h}): {t:#?}"
            );
            assert!(
                !(fourth && !first),
                "a later bead outlived the oldest (h={h})"
            );
            saw_three |= first && has(&t, "sp-sub2") && !fourth && !idle;
        }
        assert!(saw_three, "some height shows a state's oldest three beads without the rest or any idle transition");
        let mut ui = Ui::default();
        ui.set("state/SUBMITTED", Mode::Open);
        let t = text(&layout(&v, &ui, 70, 200));
        assert!(
            has(&t, "sp-sub0") && has(&t, "sp-sub7"),
            "an opened state lists every bead: {t:#?}"
        );
        assert!(
            !has(&t, "event ev0-a"),
            "opening a state does not spill its transitions' events: {t:#?}"
        );
        assert!(!t.iter().any(|l| l.contains("PIPE")), "PIPE is gone");
    }

    #[test_id(tkd9ird)]
    #[test]
    fn a_rework_bead_shows_its_rejection_type_and_folds_its_evidence() {
        let mut v = busy_view();
        let rw = Item {
            id: "sp-rw1".into(),
            prio: "P1".into(),
            title: "fix it".into(),
            age: "4m".into(),
            note: "suites-failed".into(),
            why: "test-x #3 red: wanted 1 got 0".into(),
            ..Default::default()
        };
        v.machine
            .iter_mut()
            .find(|s| s.name == "REWORK")
            .unwrap()
            .beads = vec![rw];
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        assert!(
            t.iter()
                .any(|l| l.contains("sp-rw1") && l.contains("[suites-failed]")),
            "{t:#?}"
        );
        assert!(!has(&t, "wanted 1 got 0"), "the evidence starts folded");
        assert!(
            !t.iter().any(|l| l
                .trim_start()
                .trim_start_matches(['▿', '▹', '▸', '▼', ' '])
                .starts_with("REWORK")
                && l.contains("sent back")),
            "no top-level REWORK section"
        );
        let mut ui = Ui::default();
        ui.set("state/REWORK/sp-rw1", Mode::Open);
        assert!(
            has(&text(&layout(&v, &ui, 100, 200)), "wanted 1 got 0"),
            "opening the bead shows why"
        );
    }

    #[test_id(tmd2b02)]
    #[test]
    fn empty_blocked_does_not_appear_and_the_names_are_spira_and_states() {
        let v = busy_view();
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        assert!(t[0].starts_with("SPIRA"), "{}", t[0]);
        assert!(has(&t, "STATES") && !has(&t, "STATE MACHINE"));
        assert!(!has(&t, "BLOCKED"), "empty sections are not drawn: {t:#?}");
        assert!(
            t.iter().any(|l| l.contains("WAITING ON YOU 0")),
            "no asks reads 0 on one line: {t:#?}"
        );
    }

    #[test_id(tszbpmz)]
    #[test]
    fn the_banner_shows_the_collectors_cpu_or_a_question_mark() {
        let mut v = busy_view();
        v.collect_cpu_ms_s = Some(12);
        assert!(text(&layout(&v, &Ui::default(), 100, 200))[0].contains("collect 12ms/s"));
        v.collect_cpu_ms_s = None;
        assert!(text(&layout(&v, &Ui::default(), 100, 200))[0].contains("collect ?"));
    }

    fn ask(id: &str, age: &str, title: &str) -> Item {
        Item {
            id: id.into(),
            age: age.into(),
            title: title.into(),
            ..Default::default()
        }
    }

    #[test_id(t18cdry)]
    #[test]
    fn waiting_on_you_lists_the_oldest_five_with_the_overflow_above_rounds_and_never_wraps() {
        let mut v = busy_view();
        v.rounds = vec![crate::lcview::RepoRound {
            repo: "r".into(),
            batch: "r-1".into(),
            kind: "VM round".into(),
            phase: "x".into(),
            ..Default::default()
        }];
        v.decide = (0..7).map(|k| ask(&format!("sp-ask{k}"), &format!("{}h", 7 - k), &format!("a long question title number {k} that goes on and on and on past any narrow pane"))).collect();
        v.decide[0].class = "design".into();
        for (w, h) in [(160, 77), (70, 50)] {
            let f = layout(&v, &Ui::default(), w, h);
            let t = text(&f);
            let at = |needle: &str| {
                t.iter()
                    .position(|l| l.contains(needle))
                    .unwrap_or_else(|| panic!("{needle}: {t:#?}"))
            };
            assert!(
                t[at("WAITING ON YOU")].contains("WAITING ON YOU 7"),
                "{t:#?}"
            );
            assert!(at("WAITING ON YOU") < at("ROUNDS"));
            assert!(
                at("sp-ask0") < at("sp-ask1") && at("sp-ask3") < at("sp-ask4"),
                "oldest first: {t:#?}"
            );
            assert!(
                !t.iter().any(|l| l.contains("sp-ask5")),
                "only five shown: {t:#?}"
            );
            assert!(t.iter().any(|l| l.contains("+2 more")), "{t:#?}");
            assert!(t[at("sp-ask0")].contains("design"), "{t:#?}");
            assert!(
                f.lines.len() <= h && f.lines.iter().all(|l| visible_len(l) <= w),
                "frame fits {w}x{h}"
            );
        }
    }

    #[test_id(tp1n4ed)]
    #[test]
    fn waiting_on_you_stays_on_screen_when_the_selection_is_far_down_a_tall_tree() {
        let mut v = busy_view();
        v.decide = (0..3)
            .map(|k| ask(&format!("sp-ask{k}"), "1h", "q"))
            .collect();
        let ui = Ui {
            selected: "state/READY".into(),
            ..Default::default()
        };
        let f = layout(&v, &ui, 80, 24);
        let t = text(&f);
        for k in 0..3 {
            assert!(has(&t, &format!("sp-ask{k}")), "{t:#?}");
        }
        assert!(f.lines.len() <= 24 && f.lines.iter().all(|l| visible_len(l) <= 80));
    }

    #[test_id(tq5nb8w)]
    #[test]
    fn a_stuck_batchers_whole_error_is_on_a_narrow_pane() {
        let why = format!(
            "Unable to create '{}x.lock': File exists",
            "long/".repeat(40)
        );
        let mut v = busy_view();
        v.batcher_stuck = vec![crate::lcview::StuckBatcher {
            repo: "repo-a".into(),
            why,
        }];
        let t = text(&layout(&v, &Ui::default(), 70, 200));
        assert!(
            t.iter().any(|l| l.contains("BATCHER STUCK repo-a")),
            "{t:#?}"
        );
        let bare = |s: &str| s.replace(' ', "");
        let drawn: String = t.iter().map(|l| bare(l)).collect();
        let why = bare(&v.batcher_stuck[0].why);
        assert!(drawn.contains(&why), "{t:#?}");
    }

    #[test_id(tpvzz06)]
    #[test]
    fn waiting_on_you_says_question_mark_with_the_error_when_the_asks_cannot_be_read() {
        let mut v = busy_view();
        v.decide_error = Some("spira-lc list-asks: exit 3 store down".into());
        let t = text(&layout(&v, &Ui::default(), 120, 60));
        assert!(
            t.iter()
                .any(|l| l.contains("WAITING ON YOU ?") && l.contains("store down"))
                && !has(&t, "WAITING ON YOU 0"),
            "{t:#?}"
        );
    }

    fn three_duties_one_overdue() -> View {
        let mut v = busy_view();
        v.duties = crate::lcview::DutiesView {
            open: 3,
            overdue: 1,
            oldest_overdue: Some(crate::lcview::DutyRow { id: "duty-7".into(), owner: "concierge".into(), text: "reply to Ryan about the release and then some more words that go on past any narrow pane".into(), opened_at: 1, overdue: true }),
            error: None,
        };
        v
    }

    #[test_id(tqm6v3x)]
    #[test]
    fn duties_line_sits_under_waiting_on_you_and_names_the_oldest_overdue_duty_within_the_frame() {
        let mut v = three_duties_one_overdue();
        v.decide = vec![ask("sp-ask0", "2h", "q")];
        for (w, h) in [(160, 77), (70, 50)] {
            let f = layout(&v, &Ui::default(), w, h);
            let t = text(&f);
            let at = t
                .iter()
                .position(|l| l.contains("DUTIES"))
                .unwrap_or_else(|| panic!("no DUTIES line: {t:#?}"));
            assert!(t[at].contains("DUTIES 3 open"), "{t:#?}");
            assert!(
                t[at].contains("1 OVERDUE") && t[at].contains("duty-7"),
                "{w}: {}",
                t[at]
            );
            if w == 160 {
                assert!(
                    t[at].contains("concierge") && t[at].contains("reply to Ryan"),
                    "{}",
                    t[at]
                );
            }
            let above = t.iter().position(|l| l.contains("sp-ask0")).unwrap();
            assert_eq!(
                at,
                above + 1,
                "directly below WAITING ON YOU and its rows: {t:#?}"
            );
            assert!(
                f.lines.len() <= h && f.lines.iter().all(|l| visible_len(l) <= w),
                "frame fits {w}x{h}"
            );
        }
    }

    #[test_id(tzbwexl)]
    #[test]
    fn duties_line_follows_waiting_on_you_whether_it_is_empty_or_unreadable() {
        let mut empty = three_duties_one_overdue();
        empty.decide = vec![];
        let mut failed = three_duties_one_overdue();
        failed.decide_error = Some("store down".into());
        for v in [empty, failed] {
            let t = text(&layout(&v, &Ui::default(), 70, 50));
            let at = t.iter().position(|l| l.contains("WAITING ON YOU")).unwrap();
            assert!(t[at + 1].contains("DUTIES 3 open"), "{t:#?}");
        }
    }

    #[test_id(tt4n8cz)]
    #[test]
    fn duties_line_has_no_overdue_part_once_the_overdue_duty_is_closed() {
        let mut v = three_duties_one_overdue();
        v.duties = crate::lcview::DutiesView {
            open: 2,
            overdue: 0,
            oldest_overdue: None,
            error: None,
        };
        for (w, h) in [(160, 77), (70, 50)] {
            let t = text(&layout(&v, &Ui::default(), w, h));
            let line = t
                .iter()
                .find(|l| l.contains("DUTIES"))
                .unwrap_or_else(|| panic!("no DUTIES line: {t:#?}"));
            assert!(
                line.contains("DUTIES 2 open") && !line.contains("OVERDUE"),
                "{line}"
            );
        }
    }

    #[test_id(tj9w2pk)]
    #[test]
    fn duties_line_says_question_mark_with_the_error_when_the_duties_cannot_be_read() {
        let mut v = busy_view();
        v.duties = crate::lcview::DutiesView {
            error: Some("spira-lc list-duties: exit 3 store down".into()),
            ..Default::default()
        };
        let t = text(&layout(&v, &Ui::default(), 120, 60));
        assert!(
            t.iter()
                .any(|l| l.contains("DUTIES ?") && l.contains("store down"))
                && !has(&t, "DUTIES 0"),
            "{t:#?}"
        );
    }

    #[test_id(tr9hv2j)]
    #[test]
    fn drift_is_an_alarm_line_only_when_there_is_drift() {
        let mut v = busy_view();
        assert!(
            !has(&text(&layout(&v, &Ui::default(), 100, 200)), "DRIFT"),
            "no drift, no line"
        );
        v.drift = vec!["sp-landed1".into()];
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        let at = t
            .iter()
            .position(|l| l.contains("DRIFT"))
            .expect("a drift line");
        assert!(
            at < t.iter().position(|l| l.contains("ROUND")).unwrap(),
            "the alarm sits above ROUND: {t:#?}"
        );
        assert!(has(&t, "sp-landed1"));
    }

    #[test_id(t2vcg7e)]
    #[test]
    fn the_lifecycle_page_draws_rounds_per_repo_with_staged_indented() {
        let mut v = busy_view();
        let r = |repo: &str, batch: &str, stale: bool| crate::lcview::RepoRound {
            repo: repo.into(),
            batch: batch.into(),
            kind: "VM round".into(),
            phase: "suites".into(),
            age: "5m".into(),
            stale,
            ..Default::default()
        };
        let mut spira = r("spira", "r-auto-143", false);
        spira.round.staged = vec![RoundView {
            name: "r-stage-8".into(),
            state: "STAGED".into(),
            ..Default::default()
        }];
        v.rounds = vec![
            spira,
            r("deckdumpster", "deck-1", false),
            r("spira", "r-auto-62", true),
        ];
        let t = text(&layout(&v, &Ui::default(), 120, 200));
        let at = |s: &str| {
            t.iter()
                .position(|l| l.contains(s))
                .unwrap_or_else(|| panic!("{s}: {t:#?}"))
        };
        let indent = |i: usize| t[i].len() - t[i].trim_start().len();
        assert!(indent(at("r-stage-8")) > indent(at("r-auto-143")), "{t:#?}");
        assert!(
            t[at("r-auto-62")].contains("STALE") && !has(&t, "none open"),
            "{t:#?}"
        );
        assert!(render_fragment(&v, None).contains("r-stage-8"));
    }

    #[test_id(tno4oqu)]
    #[test]
    fn a_staged_round_is_a_child_row_under_the_open_round_and_expands_to_its_members() {
        let mut v = busy_view();
        let mut staged = v.round.clone().unwrap();
        staged.name = "r-stage-1".into();
        staged.state = "STAGED".into();
        staged.members = (0..2)
            .map(|k| RoundMember {
                id: format!("sp-s{k}"),
                prio: "P1".into(),
                title: "staged member".into(),
                ejects: 0,
                ..Default::default()
            })
            .collect();
        v.round.as_mut().unwrap().staged = vec![staged];
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        let at = |s: &str| {
            t.iter()
                .position(|l| l.contains(s))
                .unwrap_or_else(|| panic!("{s}: {t:#?}"))
        };
        let (parent, child, member) = (
            at("r-auto-96"),
            at("r-stage-1 · STAGED behind r-auto-96 · fenced · 2 member(s)"),
            at("sp-s0"),
        );
        assert!(
            parent < at("sp-m0") && at("sp-m3") < child && child < member,
            "{t:#?}"
        );
        let indent = |i: usize| t[i].len() - t[i].trim_start().len();
        assert!(
            indent(member) > indent(child),
            "members sit under the child: {t:#?}"
        );
    }

    #[test_id(tvojn20)]
    #[test]
    fn a_landed_round_is_not_current_and_takes_no_foreign_pass() {
        let mut v = busy_view();
        v.rounds.clear();
        v.round = Some(RoundView {
            name: "identity-20261019T005431Z".into(),
            state: "LANDED 72m ago".into(),
            age: "72m".into(),
            passes: 1,
            ..Default::default()
        });
        v.progress = Some(crate::lcview::PassProgress {
            round: "r-auto-328".into(),
            pass: 1,
            phase: "done".into(),
            verdict: "green".into(),
            done: 475,
            total: 475,
            suites_started: 9_000,
            cap: 900,
            updated_at: 9_995,
            ..Default::default()
        });
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        let line = t
            .iter()
            .find(|l| l.contains("ROUND") && !l.contains("ROUNDS"))
            .unwrap_or_else(|| panic!("{t:#?}"));
        assert!(
            line.contains("no round running")
                && line.contains("last: identity-20261019T005431Z LANDED 72m ago"),
            "{t:#?}"
        );
        assert!(
            !t.iter()
                .any(|l| l.contains("475/475") || l.contains("pass 1")),
            "no foreign pass: {t:#?}"
        );
    }

    #[test_id(t3c70wf)]
    #[test]
    fn a_live_round_shows_its_own_pass() {
        let mut v = busy_view();
        v.progress = Some(crate::lcview::PassProgress {
            round: "r-auto-96".into(),
            pass: 2,
            phase: "done".into(),
            verdict: "green".into(),
            done: 452,
            total: 452,
            suites_started: 9_000,
            cap: 900,
            updated_at: 9_995,
            ..Default::default()
        });
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        assert!(t.iter().any(|l| l.contains("452/452")), "{t:#?}");
    }

    #[test_id(t8w9fje)]
    #[test]
    fn a_running_pass_shows_its_progress_open_under_round_and_folds_when_done() {
        use crate::lcview::PassProgress;
        let mut v = busy_view();
        v.now = 10_000;
        v.progress = Some(PassProgress {
            round: "r-auto-96".into(),
            pass: 2,
            phase: "suites".into(),
            done: 226,
            total: 452,
            red: vec!["test-x.sh".into()],
            build_started: 9_000,
            suites_started: 9_400,
            cap: 900,
            updated_at: 9_995,
            ..Default::default()
        });
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        let at = |s: &str| t.iter().position(|l| l.contains(s));
        assert!(
            has(&t, "pass 2") && has(&t, "226/452") && has(&t, "test-x.sh"),
            "{t:#?}"
        );
        assert!(
            at("pass 2").unwrap() < at("sp-m0").unwrap(),
            "the pass comes first under ROUND"
        );
        let all_collapsed = Ui {
            modes: [("round".to_string(), Mode::Collapsed)]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let pinned = text(&layout(&v, &all_collapsed, 100, 40));
        assert!(
            pinned[2].contains("⟳ r-auto-96 pass 2") && pinned[2].contains("226/452"),
            "pinned under the banner even with ROUND collapsed: {pinned:#?}"
        );
        let pass_folded = Ui {
            modes: [("round/pass".to_string(), Mode::Collapsed)]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let t = text(&layout(&v, &pass_folded, 100, 200));
        let row = t
            .iter()
            .find(|l| l.trim_start().starts_with("▸ pass 2"))
            .expect("the pass row stays when collapsed");
        assert!(
            row.contains("226/452") && row.contains("▕"),
            "the bar is on the pass row itself, no expansion needed: {t:#?}"
        );
        assert!(!has(&t, "test-x.sh"), "collapsing hides only the reds");
        v.progress.as_mut().unwrap().phase = "done".into();
        v.progress.as_mut().unwrap().verdict = "red".into();
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        assert!(
            has(&t, "pass 2") && has(&t, "226/452") && !has(&t, "test-x.sh"),
            "a finished pass folds its reds and keeps its bar: {t:#?}"
        );
        assert!(!t[2].contains("⟳"), "no pinned line once the pass is over");
    }

    #[test_id(tr5k0pd)]
    #[test]
    fn a_tests_pass_draws_its_tests_and_keeps_the_cap_clock_until_suites_start() {
        use crate::lcview::PassProgress;
        let mut v = busy_view();
        v.now = 10_000;
        v.progress = Some(PassProgress {
            round: "r-auto-96".into(),
            pass: 2,
            phase: "unit-tests".into(),
            done: 3120,
            total: 11240,
            tests: true,
            build_started: 9_000,
            suites_started: 0,
            cap: 900,
            updated_at: 9_995,
            ..Default::default()
        });
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        let row = t
            .iter()
            .find(|l| l.contains("pass 2"))
            .expect("the pass row")
            .clone();
        assert!(
            row.contains("▕█████░░░░░░░░░░░░░░░▏ 3120/11240 tests · 0 red")
                && !row.contains("of 15m"),
            "{row}"
        );
        v.progress.as_mut().unwrap().suites_started = 9_700;
        let t = text(&layout(&v, &Ui::default(), 100, 200));
        assert!(
            t.iter()
                .any(|l| l.contains("3120/11240 tests") && l.contains("5m00s of 15m")),
            "{t:#?}"
        );
    }

    #[test_id(t2iyuo7)]
    #[test]
    fn auto_shrinks_around_what_the_operator_opened() {
        let v = busy_view();
        let mut ui = Ui::default();
        ui.set("recent", Mode::Open);
        let t = text(&layout(&v, &ui, 70, 50));
        assert!(has(&t, "sp-r9"), "an OPEN section is shown whole: {t:#?}");
        assert!(has(&t, "sp-w0"), "NOW still shows");
    }

    #[test_id(t7q8956)]
    #[test]
    fn reset_returns_a_subtree_to_auto() {
        let mut ui = Ui::default();
        ui.set("state", Mode::Open);
        ui.set("state/READY", Mode::Collapsed);
        ui.set("state/READY/TO0", Mode::Open);
        ui.set("now", Mode::Collapsed);
        ui.reset("state");
        assert_eq!(ui.modes.len(), 1);
        assert_eq!(ui.mode("now"), Mode::Collapsed);
        assert_eq!(parent_key("state/READY/TO0"), Some("state/READY"));
    }

    #[test_id(toursy1)]
    #[test]
    fn the_page_draws_every_node_of_the_panes_tree_in_order() {
        let v = busy_view();
        let page = render_page(&v, None, 5);
        let mut keys = Vec::new();
        fn walk(n: &[Node], out: &mut Vec<String>) {
            for x in n {
                out.push(x.key.clone());
                walk(&x.kids, out);
            }
        }
        walk(&tree(&v), &mut keys);
        assert!(keys.len() > 10, "a busy view has a real tree");
        let mut at = 0;
        for k in &keys {
            let needle = format!("data-key=\"{}\"", html_esc(k));
            let i = page[at..].find(&needle).unwrap_or_else(|| {
                panic!("node {k} is missing from the page, or out of the pane's order")
            });
            at += i + needle.len();
        }
        let frag = render_fragment(&v, None);
        assert!(frag.contains("\"tree\"") && frag.contains("\"banner\""));
    }

    #[test_id(tde3enc)]
    #[test]
    fn a_page_line_keeps_the_panes_styles_and_links_bead_ids() {
        let h = ansi_html(&format!("{RED}sp-ab1c red{R} and <x> sp-q2.3. not-sp-zz"));
        assert!(
            h.contains("<span class=red><a href=/beads/sp-ab1c>sp-ab1c</a> red</span>"),
            "{h}"
        );
        assert!(h.contains("&lt;x&gt;"), "text is escaped: {h}");
        assert!(
            h.contains("<a href=/beads/sp-q2.3>sp-q2.3</a>."),
            "a trailing dot is not part of the id: {h}"
        );
        assert!(
            !h.contains("/beads/sp-zz"),
            "only a bead id at a word boundary is linked: {h}"
        ); // not a path: a URL route
    }

    #[test_id(tpbyq2c)]
    #[test]
    fn an_osc8_hyperlink_becomes_an_escaped_anchor_and_a_foreign_scheme_does_not() {
        let h = ansi_html(&crate::lcview::osc8("https://x.test/p?a=1&b=\"2\""));
        assert_eq!(h, "<a href=\"https://x.test/p?a=1&amp;b=&quot;2&quot;\">https://x.test/p?a=1&amp;b=&quot;2&quot;</a>");
        assert_eq!(
            ansi_html(&crate::lcview::osc8("/rounds/r-1")),
            "<a href=\"/rounds/r-1\">/rounds/r-1</a>"
        ); // not a path: a URL route
        let bad = ansi_html(&crate::lcview::osc8("javascript:alert(1)"));
        assert!(!bad.contains("<a "), "{bad}");
    }

    #[test_id(tzuqjhz)]
    #[test]
    fn an_open_section_shows_its_open_line_and_a_folded_one_its_summary() {
        let n = Node::new("now/sp-w0", "head title")
            .open_line("head")
            .kids(vec![Node::new("now/sp-w0/title", "title")]);
        let mut h = String::new();
        node_html(&n, &mut h);
        assert!(
            h.contains(
                "<span class=closed-line>head title</span><span class=open-line>head</span>"
            ),
            "{h}"
        );
        assert!(
            h.starts_with("<details data-key=\"now/sp-w0\" open>"),
            "AUTO-open nodes start open: {h}"
        );
    }

    #[test_id(tp6j39c)]
    #[test]
    fn every_drawn_row_names_its_node() {
        let f = layout(&busy_view(), &Ui::default(), 70, 50);
        assert!(!f.rows.is_empty());
        for (row, key) in &f.rows {
            assert!(f.all_keys.contains(key), "{key}");
            assert!(*row < f.lines.len());
        }
    }

    #[test_id(t8kgu0f)]
    #[test]
    fn an_expanded_dwarf_puts_its_bead_title_first_and_whole() {
        let mut ui = Ui::default();
        ui.set("now", Mode::Open);
        ui.set("now/sp-w0", Mode::Open);
        let f = layout(&busy_view(), &ui, 200, 80);
        let row = |key: &str| {
            f.rows
                .iter()
                .find(|(_, k)| k == key)
                .map(|(r, _)| strip(&f.lines[*r]))
                .expect(key)
        };
        assert!(
            !row("now/sp-w0").contains("title of sp-w0"),
            "the open dwarf line drops the title"
        );
        assert!(row("now/sp-w0/title").contains("title of sp-w0"));
        let (r0, _) = f.rows.iter().find(|(_, k)| k == "now/sp-w0").unwrap();
        assert_eq!(
            f.rows
                .iter()
                .find(|(r, _)| r == &(r0 + 1))
                .map(|(_, k)| k.as_str()),
            Some("now/sp-w0/title")
        );
        ui.set("now/sp-w0", Mode::Collapsed);
        let f = layout(&busy_view(), &ui, 200, 80);
        let (r, _) = f.rows.iter().find(|(_, k)| k == "now/sp-w0").unwrap();
        assert!(
            strip(&f.lines[*r]).contains("title of sp-w0"),
            "a folded dwarf keeps the title on its line"
        );
    }

    #[test_id(t0wzjod)]
    #[test]
    fn a_certified_beads_detail_shows_its_gate_runs_phase_times() {
        use crate::lcview::{view, GateRun, Row, Snapshot};
        let row = Row {
            id: "sp-g".into(),
            state: "CERTIFIED".into(),
            repo: "spira".into(),
            since: 99_000,
            updated_at: 99_000,
            ..Default::default()
        };
        let mut s = Snapshot {
            now: 100_000,
            rows: vec![row],
            ..Default::default()
        };
        s.gate_runs.insert(
            "sp-g".into(),
            GateRun {
                phases: "fences:9,build:654,test:72".into(),
                compiled: 138,
                fresh: 178,
                build_dir: "cold: mtimes not aged".into(),
            },
        );
        let mut ui = Ui::default();
        ui.set("state/CERTIFIED", Mode::Open);
        ui.set("state/CERTIFIED/sp-g", Mode::Open);
        let f = layout(&view(&s), &ui, 200, 80);
        let text = f
            .lines
            .iter()
            .map(|l| strip(l))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("build 654s"), "{text}");
        assert!(text.contains("compiled 138 · fresh 178"), "{text}");
        assert!(text.contains("build dir cold: mtimes not aged"), "{text}");
    }

    #[test_id(tdg7lmv)]
    #[test]
    fn a_round_counts_one_pass_per_attribution_not_per_eject() {
        use crate::lcview::passes;
        assert_eq!(passes(&[]), 1);
        assert_eq!(passes(&[1000, 1012]), 2, "two ejects from one red pass");
        assert_eq!(passes(&[1000, 1012, 2000]), 3);
    }

    #[test_id(tnm7ue1)]
    #[test]
    fn clip_never_breaks_an_escape_or_exceeds_the_width() {
        let s = format!("{B}abcdefghij{R}{RED}klmnop{R}");
        let c = clip(&s, 8);
        assert_eq!(strip(&c).chars().count(), 8);
        assert!(c.ends_with(R));
    }

    #[test_id(ttntvtc)]
    #[test]
    fn the_pane_draws_a_line_for_a_stopped_program_none_when_all_run_and_one_when_unknown() {
        let drawn = |lines: &[&str]| {
            let mut v = three_duties_one_overdue();
            v.programs.lines = lines.iter().map(|l| l.to_string()).collect();
            text(&layout(&v, &Ui::default(), 160, 77))
                .into_iter()
                .filter(|l| l.contains("PROGRAMS"))
                .collect::<Vec<_>>()
        };
        let stopped = drawn(&["worker-git stopped 2h ago: exit status: 3"]);
        assert_eq!(stopped.len(), 1, "{stopped:#?}");
        assert!(stopped[0].contains("worker-git") && stopped[0].contains("2h ago"));
        assert!(drawn(&[]).is_empty());
        assert!(drawn(&["programs unknown: no answer"])[0].contains("unknown"));
    }
}
