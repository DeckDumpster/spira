//! The one writer of bd's status for a bead the control plane owns: a work bead follows its
//! lifecycle record, a decision bead follows its ask, and an epic closes when every child is
//! terminal. An open ask whose work item is over is withdrawn first, so its bead follows. bd's status is never read back into the control plane here. The `Bd` port's
//! status writes appear in this file and nowhere else in spira-lc (lifecycle-guard's
//! `bd-status-write` rule).

use std::collections::{BTreeMap, BTreeSet};

use lifecycle::ask::AskState;
use lifecycle::bead::BeadState;
use serde_json::Value;

use crate::callers::{
    bead_field, s, show_cause, usage, Answer, Bd, Machine, APPLIED, CANNOT_TELL, NO_ROW, REFUSED,
};

const CHUNK: usize = 100;
/// The most events one `--since-seq` pass reads, so a cursor far behind still answers as a call.
pub(crate) const EVENTS_PER_PASS: usize = 500;
const USE: &str = "reconcile-content [--apply | --dry-run] [--since-seq N] [<bead-id>...]";

pub(crate) fn terminal(state: &str) -> bool {
    BeadState::from_str(state).is_some_and(BeadState::is_terminal)
}

fn cannot(why: String) -> Answer {
    Answer {
        code: CANNOT_TELL,
        stderr: format!("spira-lc reconcile-content: {why}\n"),
        ..Default::default()
    }
}

/// `plan items|children <args>`'s item list.
fn plan(m: &mut dyn Machine, args: &[&str]) -> Result<Vec<Value>, String> {
    let mut argv = vec!["plan".to_string()];
    argv.extend(args.iter().map(|a| a.to_string()));
    let (rc, out) = m.call(&argv);
    if rc != 0 {
        return Err(out.trim().to_string());
    }
    match serde_json::from_str::<Value>(out.trim())
        .ok()
        .and_then(|mut v| v.get_mut("items").map(Value::take))
    {
        Some(Value::Array(items)) => Ok(items),
        _ => Err(format!(
            "plan {} answered no item list",
            args.first().unwrap_or(&"")
        )),
    }
}

/// `plan items` over `ids` in chunks, with `extra` flags.
fn items_of(m: &mut dyn Machine, ids: &[String], extra: &[&str]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    for chunk in ids.chunks(CHUNK) {
        let joined = chunk.join(",");
        let mut args = vec!["items", "--ids", &joined];
        args.extend(extra);
        out.extend(plan(m, &args)?);
    }
    Ok(out)
}

/// The lifecycle records of `ids` alone, by bead id.
fn records_of(
    m: &mut dyn Machine,
    ids: &[String],
) -> Result<BTreeMap<String, (String, String)>, String> {
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(CHUNK) {
        let (rc, text) = m.call(&["list".into(), "--ids".into(), chunk.join(",")]);
        if rc != 0 {
            return Err(format!("lifecycle list failed: {}", text.trim()));
        }
        let Ok(Value::Array(rows)) = serde_json::from_str::<Value>(text.trim()) else {
            return Err("lifecycle list is not a JSON array".into());
        };
        out.extend(
            rows.iter()
                .map(|r| (s(r, "bead_id"), (s(r, "state"), s(r, "reason")))),
        );
    }
    Ok(out)
}

fn work_reason(state: &str, row_reason: &str) -> String {
    let why = Some(row_reason.trim())
        .filter(|r| !r.is_empty())
        .map(|r| format!(" Row reason: {r}\n"))
        .unwrap_or_default();
    let outcome = if state == "DONE" {
        "done-without-landing (no commit landed; the row says delivered by hand)"
    } else {
        &state.to_lowercase()
    };
    format!("OUTCOME: {outcome}\nClosed by reconcile-content: the lifecycle row is {state}, so the content bead ends with it.\n{why}")
}

fn ask_reason(state: &str, quote: &str) -> String {
    format!("ask {}: {quote}", state.to_lowercase())
}

fn with_account(reason: String, account: Option<&str>) -> String {
    match account.map(str::trim).filter(|a| !a.is_empty()) {
        Some(account) => format!("{reason}\n{account}"),
        None => reason,
    }
}

const ACTOR: &str = "reconcile-content";

/// An open ask whose work bead ended in `state`.
struct Withdrawal {
    ask: String,
    work: String,
    state: BeadState,
}

impl Withdrawal {
    fn item(&self) -> String {
        format!("work item {} {}", self.work, self.state.as_str())
    }

    fn quote(&self) -> String {
        format!(
            "work item {} is {}; this ask no longer holds anything",
            self.work,
            self.state.as_str()
        )
    }
}

/// What one pass would write: `(id, why it closes, reason)`.
struct Close {
    id: String,
    why: String,
    reason: String,
}

/// `reconcile-content [--apply | --dry-run] [--since-seq N] [<id>...]` — close in bd every bead the control
/// plane says is over and bd still holds open: a work bead whose record is terminal, a decision
/// bead whose ask is closed, and an epic every one of whose children is terminal. Every pass also
/// withdraws the open asks [`moot_asks`] finds and closes their decision beads. Dry run unless
/// `--apply`. `--since-seq N` reads only the work beads and asks with an event after N (plus any
/// named) and the epics above them, withdraws only among those, and prints `through-seq: M`. It
/// reads at most [`EVENTS_PER_PASS`] events, and prints `more-events: true` when M is short of the head.
///
/// Exit: 0 done (or listed) · 2 cannot tell · 3 a bd close failed.
pub fn reconcile_content(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let apply = args.iter().any(|a| a == "--apply");
    if apply && args.iter().any(|a| a == "--dry-run") {
        return usage(&format!("{USE} (--apply and --dry-run together)"));
    }
    let since = args
        .iter()
        .position(|a| a == "--since-seq")
        .map(|i| args.get(i + 1).cloned().unwrap_or_default());
    let mut only: Vec<String> = Vec::new();
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        match a.as_str() {
            "--apply" | "--dry-run" => {}
            "--since-seq" => {
                rest.next();
            }
            f if f.starts_with('-') => return usage(&format!("{USE} (unknown flag {f})")),
            _ => only.push(a.clone()),
        }
    }
    let mut through = None;
    let mut scope: Option<BTreeSet<String>> = None;
    let mut asked: BTreeSet<String> = only.iter().cloned().collect();
    let mut moved: Vec<String> = Vec::new();
    let mut more = false;
    if let Some(since) = &since {
        if since.parse::<u64>().is_err() {
            return usage(&format!("{USE} (--since-seq wants a number)"));
        }
        let (rc, out) = m.call(&[
            "event-seq".into(),
            "--since".into(),
            since.clone(),
            "--limit".into(),
            EVENTS_PER_PASS.to_string(),
        ]);
        let Some(tail) = (rc == 0)
            .then(|| serde_json::from_str::<Value>(out.trim()).ok())
            .flatten()
        else {
            return cannot(format!("event-seq unreadable: {}", out.trim()));
        };
        through = tail["seq"].as_u64();
        more = tail["more"].as_bool() == Some(true);
        let ids = |field: &str| {
            tail[field]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|k| k.as_str().map(str::to_string))
                .collect::<Vec<_>>()
        };
        asked.extend(ids("asks"));
        moved = ids("keys");
        let mut keys: BTreeSet<String> = moved.iter().cloned().collect();
        keys.extend(only.iter().cloned());
        scope = Some(keys);
    }
    let full_pass = scope.is_none() && only.is_empty();
    let open_rows = if full_pass {
        match plan(m, &["items", "--open"]) {
            Ok(rows) => rows,
            Err(e) => return cannot(format!("content store unreadable: {e}")),
        }
    } else {
        Vec::new()
    };
    let recs = match &scope {
        Some(keys) => records_of(m, &keys.iter().cloned().collect::<Vec<_>>()),
        None if !only.is_empty() => records_of(m, &only),
        None => records_of(m, &open_rows.iter().map(|r| s(r, "id")).collect::<Vec<_>>()),
    };
    let recs = match recs {
        Ok(r) => r,
        Err(e) => return cannot(e),
    };
    let in_scope = |id: &str| match &scope {
        Some(keys) => keys.contains(id),
        None => only.is_empty() || only.iter().any(|i| i == id),
    };
    let mut closes = Vec::new();
    let terminal_ids: Vec<String> = recs
        .iter()
        .filter(|(id, (st, _))| terminal(st) && in_scope(id))
        .map(|(id, _)| id.clone())
        .collect();
    let by_id = scope.is_none() && !only.is_empty();
    let named_open = if by_id {
        items_of(m, &only, &["--open"])
    } else {
        Ok(Vec::new())
    };
    let work_open = if full_pass {
        Ok(open_rows
            .iter()
            .filter(|r| terminal_ids.contains(&s(r, "id")))
            .cloned()
            .collect())
    } else if by_id {
        named_open.clone().map(|rows| {
            rows.into_iter()
                .filter(|r| terminal_ids.contains(&s(r, "id")))
                .collect()
        })
    } else {
        items_of(m, &terminal_ids, &["--open"])
    };
    match work_open {
        Ok(open) => {
            // A no-record type with a record left from before (an epic, an ask's decision bead)
            // follows its own owner below, never that record.
            let work = open.iter().filter(|r| {
                spira_config::nonwork::is_work_type(r.get("issue_type").and_then(Value::as_str))
            });
            for id in work.map(|r| s(r, "id")).filter(|i| !i.is_empty()) {
                let (state, reason) = &recs[&id];
                closes.push(Close {
                    why: format!("lifecycle {state}"),
                    reason: work_reason(state, reason),
                    id,
                });
            }
        }
        Err(e) => return cannot(format!("content store unreadable: {e}")),
    }
    // An unreadable ask or epic half is reported after the work beads' closes are written, so
    // it never holds them back.
    let mut unread = Vec::new();
    let asked: Vec<String> = asked.into_iter().collect();
    let known_asks = if full_pass {
        Some(open_rows.as_slice())
    } else {
        named_open.as_deref().ok().filter(|_| by_id)
    };
    let mut named = Vec::new();
    match closed_asks(
        m,
        (!full_pass).then_some(asked.as_slice()),
        known_asks,
        &mut named,
    ) {
        Ok(c) => closes.extend(c),
        Err(e) => unread.push(e),
    }
    let withdrawals = match &since {
        // An ask turns moot without an event of its own only when its work bead ends.
        Some(_) => {
            let ended: BTreeSet<String> = moved
                .into_iter()
                .filter(|id| recs.get(id).is_some_and(|(st, _)| voiding(st).is_some()))
                .collect();
            moot_asks(m, named, Some(&ended))
        }
        None if !only.is_empty() => moot_asks(m, named, Some(&BTreeSet::new())),
        None => moot_asks(m, named, None),
    }
    .unwrap_or_else(|e| {
        unread.push(e);
        Vec::new()
    });
    let epics = match &scope {
        Some(keys) => parents_of(
            m,
            &keys
                .iter()
                .chain(&asked)
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>(),
        )
        .map(|mut p| {
            p.extend(only.iter().cloned());
            p
        }),
        None if !only.is_empty() => Ok(only.clone()),
        None => Ok(Vec::new()),
    };
    let epic_rows: Vec<Value> = open_rows
        .iter()
        .filter(|r| s(r, "issue_type") == "epic")
        .cloned()
        .collect();
    let known_open = if full_pass {
        Some(epic_rows.as_slice())
    } else {
        named_open.as_deref().ok().filter(|_| by_id)
    };
    let found = epics.and_then(|e| {
        if full_pass {
            complete_epics(m, &recs, &e, known_open)
        } else {
            moved_epics(m, &recs, e, known_open, since.is_some())
        }
    });
    match found {
        // A close by id writes that id alone.
        Ok(c) => closes.extend(c.into_iter().filter(|c| !by_id || only.contains(&c.id))),
        Err(e) => unread.push(e),
    }
    if apply {
        if let Err((code, why)) = crate::skew::guard(m) {
            return Answer {
                code,
                stderr: format!("spira-lc reconcile-content: {why}\n"),
                ..Default::default()
            };
        }
    }
    let mut code = APPLIED;
    let (mut lines, mut done) = if apply {
        // A control-store write: made here even when the bd closes below are owed.
        let w = withdraw(m, &withdrawals);
        if w.failed {
            code = REFUSED;
        }
        match beads_of(m, w.ended, None) {
            Ok(beads) => closes.extend(beads),
            Err(e) => unread.push(e),
        }
        (w.lines, w.done)
    } else {
        (
            withdrawals.iter().map(would_withdraw).collect(),
            withdrawals.len(),
        )
    };
    let mut owed = Vec::new();
    let owe = apply && crate::settle::has_settler();
    for c in closes {
        if !apply {
            lines.push(format!("would close {} ({})", c.id, c.why));
            done += 1;
            continue;
        }
        if owe {
            lines.push(format!("owed {} ({})", c.id, c.why));
            owed.push((c.id, c.reason));
            done += 1;
            continue;
        }
        match bd.close(&c.id, &c.reason) {
            Ok(()) => {
                lines.push(format!("closed {} ({})", c.id, c.why));
                done += 1;
            }
            Err(e) => {
                lines.push(format!("failed {}: {}", c.id, e.trim()));
                code = REFUSED;
            }
        }
    }
    if let Some(seq) = through {
        lines.push(format!("through-seq: {seq}"));
    }
    if more {
        lines.push("more-events: true".into());
    }
    lines.push(format!(
        "reconcile-content: {done} {}",
        if owe {
            "owed"
        } else if apply {
            "closed"
        } else {
            "would close (dry run; --apply to write)"
        }
    ));
    let mut a = Answer::out(code, lines.join("\n"));
    a.owed = owed.into();
    if !unread.is_empty() {
        a.code = CANNOT_TELL;
        a.stderr = unread
            .iter()
            .map(|e| format!("spira-lc reconcile-content: {e}\n"))
            .collect();
    }
    a
}

/// `list-asks`'s rows in `state`.
fn asks_listed(m: &mut dyn Machine, state: &str) -> Result<Vec<Value>, String> {
    let (rc, out) = m.call(&["list-asks".into(), "--state".into(), state.into()]);
    if rc != 0 {
        return Err(format!("list-asks failed: {}", out.trim()));
    }
    match serde_json::from_str::<Value>(out.trim()) {
        Ok(Value::Array(asks)) => Ok(asks),
        _ => Err("list-asks is not a JSON array".into()),
    }
}

/// `show-ask <id>`: `None` when there is no ask.
fn shown_ask(m: &mut dyn Machine, id: &str) -> Result<Option<Value>, String> {
    let (rc, out) = m.call(&["show-ask".into(), id.into()]);
    match rc {
        0 => serde_json::from_str(out.trim())
            .map(Some)
            .map_err(|e| format!("show-ask: not JSON: {e}")),
        1 => Ok(None),
        _ => Err(format!("show-ask failed: {}", out.trim())),
    }
}

/// The state `state` names when it ends every ask on its work bead. Not DONE: a design item is
/// DONE while the ask to approve it is still unanswered.
fn voiding(state: &str) -> Option<BeadState> {
    BeadState::from_str(state).filter(|s| {
        matches!(
            s,
            BeadState::Landed | BeadState::Superseded | BeadState::Dropped
        )
    })
}

/// Each moot OPEN ask among `named`, already read, and among the asks on a work bead in `on`
/// (`None`: on any bead). The asks are listed only when `on` could hold one.
fn moot_asks(
    m: &mut dyn Machine,
    named: Vec<Value>,
    on: Option<&BTreeSet<String>>,
) -> Result<Vec<Withdrawal>, String> {
    let mut asks = named;
    if on.is_none_or(|beads| !beads.is_empty()) {
        let named: BTreeSet<String> = asks.iter().map(|a| s(a, "ask_id")).collect();
        asks.extend(
            asks_listed(m, AskState::Open.as_str())?
                .into_iter()
                .filter(|a| {
                    !named.contains(&s(a, "ask_id"))
                        && on.is_none_or(|beads| beads.contains(&s(a, "work_bead")))
                }),
        );
    }
    let held: Vec<(String, String)> = asks
        .iter()
        .map(|a| (s(a, "ask_id"), s(a, "work_bead")))
        .filter(|(_, w)| !w.is_empty())
        .collect();
    let work: BTreeSet<String> = held.iter().map(|(_, w)| w.clone()).collect();
    let recs = records_of(m, &work.into_iter().collect::<Vec<_>>())?;
    Ok(held
        .into_iter()
        .filter_map(|(ask, work)| {
            let state = voiding(&recs.get(&work)?.0)?;
            Some(Withdrawal { ask, work, state })
        })
        .collect())
}

fn would_withdraw(w: &Withdrawal) -> String {
    format!("would withdraw ask {} ({})", w.ask, w.item())
}

#[derive(Default)]
struct Withdrawn {
    lines: Vec<String>,
    done: usize,
    failed: bool,
    /// The asks no longer OPEN, as `ask id -> (state, quote)`.
    ended: BTreeMap<String, (String, String)>,
}

/// Withdraws each of `asks`. A refusal because the ask closed since it was read is quiet and
/// done; one that leaves it OPEN is a failure, so the caller tries it again.
fn withdraw(m: &mut dyn Machine, asks: &[Withdrawal]) -> Withdrawn {
    let mut out = Withdrawn::default();
    for w in asks {
        let quote = w.quote();
        let argv = [
            "close-ask",
            &w.ask,
            "--exit",
            "withdrawn",
            "--quote",
            &quote,
            "--actor",
            ACTOR,
        ]
        .map(String::from);
        let (rc, why) = m.call(&argv);
        if rc == 0 {
            out.lines
                .push(format!("withdrew ask {} ({})", w.ask, w.item()));
            out.done += 1;
            out.ended
                .insert(w.ask.clone(), (AskState::Withdrawn.as_str().into(), quote));
            continue;
        }
        match shown_ask(m, &w.ask) {
            Ok(Some(now)) if s(&now, "state") != AskState::Open.as_str() => {
                out.done += 1;
                out.ended
                    .insert(w.ask.clone(), (s(&now, "state"), s(&now, "quote")));
            }
            _ => {
                out.lines.push(format!("failed {}: {}", w.ask, why.trim()));
                out.failed = true;
            }
        }
    }
    out
}

/// Every ask the control plane holds closed whose decision bead bd still holds open: among
/// `among`, or of every ask there is when it is `None`. `still_open` takes the asks among `among`
/// read as OPEN.
fn closed_asks(
    m: &mut dyn Machine,
    among: Option<&[String]>,
    open: Option<&[Value]>,
    still_open: &mut Vec<Value>,
) -> Result<Vec<Close>, String> {
    let mut closed: BTreeMap<String, (String, String)> = BTreeMap::new();
    if let Some(ids) = among {
        for id in ids {
            let Some(ask) = shown_ask(m, id)? else {
                continue;
            };
            if s(&ask, "state") == "OPEN" {
                still_open.push(ask);
            } else {
                closed.insert(id.clone(), (s(&ask, "state"), s(&ask, "quote")));
            }
        }
    } else {
        let asks = asks_listed(m, "ALL")?;
        closed.extend(
            asks.iter()
                .filter(|a| s(a, "state") != "OPEN")
                .map(|a| (s(a, "ask_id"), (s(a, "state"), s(a, "quote")))),
        );
    }
    beads_of(m, closed, open)
}

/// The closes of the decision beads, among those bd still holds open, of the asks in `closed`
/// (`ask id -> (state, quote)`).
fn beads_of(
    m: &mut dyn Machine,
    closed: BTreeMap<String, (String, String)>,
    open: Option<&[Value]>,
) -> Result<Vec<Close>, String> {
    let ids: Vec<String> = closed.keys().cloned().collect();
    let fetched;
    let open = match open {
        Some(rows) => rows,
        None => {
            fetched = items_of(m, &ids, &["--open"])?;
            &fetched
        }
    };
    Ok(open
        .iter()
        .map(|r| s(r, "id"))
        .filter_map(|id| {
            let (state, quote) = closed.get(&id)?;
            Some(Close {
                why: format!("ask {state}"),
                reason: ask_reason(state, quote),
                id,
            })
        })
        .collect())
}

/// The parents named by `ids`' parent-child edges.
fn parents_of(m: &mut dyn Machine, ids: &[String]) -> Result<Vec<String>, String> {
    let rows = items_of(m, ids, &[])?;
    let parents: BTreeSet<String> = rows
        .iter()
        .map(|r| s(r, "parent"))
        .filter(|p| !p.is_empty())
        .collect();
    Ok(parents.into_iter().collect())
}

/// Whether a child with no lifecycle record is closed, from its planning row. With no record
/// the control plane holds no state for it, so bd's status is the state it has, read through
/// `spira_config::nonwork`: a decision bead's as the planning copy of its ask (which may trail
/// the ask record by one pass), anything else as a member of its epic. That last kind is a
/// stand-in when the child is a work type: a rowless task predates its record (the import
/// carries records; create-bead gives every new one a record), and is counted by bd as
/// close-epic always counted it, not by a state the machine holds.
fn rowless_closed(row: &Value) -> bool {
    use spira_config::nonwork::{row_closed, Kind};
    row_closed(
        if s(row, "issue_type") == "decision" {
            Kind::Ask
        } else {
            Kind::Epic
        },
        row,
    )
}

fn children_of(m: &mut dyn Machine, epics: &[String]) -> Result<Vec<Value>, String> {
    let mut children = Vec::new();
    for chunk in epics.chunks(CHUNK) {
        children.extend(plan(m, &["children", "--ids", &chunk.join(",")])?);
    }
    Ok(children)
}

fn epic_close(id: String, counts: &BTreeMap<String, usize>) -> Close {
    let summary = counts
        .iter()
        .map(|(k, n)| format!("{n} {k}"))
        .collect::<Vec<_>>()
        .join(", ");
    Close { reason: format!("OUTCOME: epic-complete: {summary}\nClosed by reconcile-content: every child is terminal.\n"), why: format!("epic-complete: {summary}"), id }
}

/// How many of `children` ended in each state, when there is at least one and all have ended: a
/// child ends when its record is terminal or, with no record, when `closed` says so.
fn ended(
    children: &[&Value],
    recs: &BTreeMap<String, (String, String)>,
    closed: impl Fn(&Value) -> bool,
) -> Option<BTreeMap<String, usize>> {
    let mut counts = BTreeMap::new();
    for child in children {
        let state = match recs.get(&s(child, "id")) {
            Some((st, _)) if terminal(st) => st.clone(),
            None if closed(child) => "CLOSED".into(),
            _ => return None,
        };
        *counts.entry(state).or_default() += 1;
    }
    (!counts.is_empty()).then_some(counts)
}

fn epics_in(rows: &[Value]) -> impl Iterator<Item = String> + '_ {
    rows.iter()
        .filter(|r| s(r, "issue_type") == "epic")
        .map(|r| s(r, "id"))
}

/// Each open epic among `ids` whose every child is terminal, as bd holds the children now.
fn complete_epics(
    m: &mut dyn Machine,
    recs: &BTreeMap<String, (String, String)>,
    ids: &[String],
    open: Option<&[Value]>,
) -> Result<Vec<Close>, String> {
    let rows = match open {
        Some(rows) => rows.to_vec(),
        None => items_of(m, ids, &["--open"])?,
    };
    let epics: Vec<String> = epics_in(&rows).collect();
    let children = children_of(m, &epics)?;
    let mut recs = recs.clone();
    let missing: Vec<String> = children
        .iter()
        .map(|c| s(c, "id"))
        .filter(|id| !recs.contains_key(id))
        .collect();
    recs.extend(records_of(m, &missing)?);
    Ok(epics
        .into_iter()
        .filter_map(|id| {
            let own: Vec<&Value> = children.iter().filter(|c| s(c, "parent") == id).collect();
            ended(&own, &recs, rowless_closed).map(|counts| epic_close(id, &counts))
        })
        .collect())
}

/// [`complete_epics`] for a pass that reads only what moved. Nothing says a store close this pass
/// lists has happened, and none of them is an event a later pass would see, so a child counts as
/// closed once its ask is closed or it is itself a complete epic. `open` is the rows of `ids`
/// already read; `upward` also judges the epics above each complete one.
fn moved_epics(
    m: &mut dyn Machine,
    recs: &BTreeMap<String, (String, String)>,
    ids: Vec<String>,
    mut open: Option<&[Value]>,
    upward: bool,
) -> Result<Vec<Close>, String> {
    let mut recs = recs.clone();
    let mut kids: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut asks_closed: BTreeSet<String> = BTreeSet::new();
    let mut complete: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut next = ids;
    while !next.is_empty() {
        let rows = match open.take() {
            Some(rows) => rows.to_vec(),
            None => items_of(m, &next, &["--open"])?,
        };
        let mut frontier: Vec<String> = epics_in(&rows).collect();
        while !frontier.is_empty() {
            frontier.retain(|id| !kids.contains_key(id));
            kids.extend(frontier.iter().map(|id| (id.clone(), Vec::new())));
            let children = children_of(m, &frontier)?;
            let missing: Vec<String> = children
                .iter()
                .map(|c| s(c, "id"))
                .filter(|id| !recs.contains_key(id))
                .collect();
            recs.extend(records_of(m, &missing)?);
            frontier = Vec::new();
            for child in children {
                let id = s(&child, "id");
                if !recs.contains_key(&id) && !rowless_closed(&child) {
                    match s(&child, "issue_type").as_str() {
                        "epic" => frontier.push(id),
                        "decision"
                            if shown_ask(m, &id)?
                                .is_some_and(|a| s(&a, "state") != AskState::Open.as_str()) =>
                        {
                            asks_closed.insert(id);
                        }
                        _ => {}
                    }
                }
                if let Some(siblings) = kids.get_mut(&s(&child, "parent")) {
                    siblings.push(child);
                }
            }
        }
        let mut newly = Vec::new();
        loop {
            let found: Vec<(String, BTreeMap<String, usize>)> = kids
                .iter()
                .filter(|(id, _)| !complete.contains_key(*id))
                .filter_map(|(id, children)| {
                    let closed = |c: &Value| {
                        rowless_closed(c)
                            || asks_closed.contains(&s(c, "id"))
                            || complete.contains_key(&s(c, "id"))
                    };
                    ended(&children.iter().collect::<Vec<_>>(), &recs, closed)
                        .map(|counts| (id.clone(), counts))
                })
                .collect();
            if found.is_empty() {
                break;
            }
            newly.extend(found.iter().map(|(id, _)| id.clone()));
            complete.extend(found);
        }
        next = if upward {
            parents_of(m, &newly)?
                .into_iter()
                .filter(|p| !kids.contains_key(p))
                .collect()
        } else {
            Vec::new()
        };
    }
    Ok(complete
        .into_iter()
        .map(|(id, counts)| epic_close(id, &counts))
        .collect())
}

/// Settle a store close `close` answered as owed: the row is already terminal.
pub fn settle_owed(bd: &mut dyn Bd, id: &str, reason: &str) -> Result<(), String> {
    bd.close(id, reason)
}

/// Reopen `id` in bd now when its lifecycle record is live. `Ok(false)`: the bead has no record.
pub fn settle_reopen(m: &mut dyn Machine, bd: &mut dyn Bd, id: &str) -> Result<bool, String> {
    match record_state(m, id)? {
        None => Ok(false),
        Some(state) if !terminal(&state) => bd.reopen(id).map(|()| true),
        Some(_) => Ok(true),
    }
}

/// Settle a reopen the settler owes: bd follows the row only while it still reads READY or
/// REWORK, so a bead claimed again or finished meanwhile is not touched.
pub fn settle_owed_reopen(m: &mut dyn Machine, bd: &mut dyn Bd, id: &str) -> Result<(), String> {
    match record_state(m, id)? {
        Some(state) if state == "READY" || state == "REWORK" => bd.reopen(id),
        _ => Ok(()),
    }
}

pub(crate) fn record_state(m: &mut dyn Machine, id: &str) -> Result<Option<String>, String> {
    match show_cause(m, id) {
        Ok(v) => Ok(Some(bead_field(&v, "state"))),
        Err((NO_ROW, _)) => Ok(None),
        Err((rc, why)) => Err(format!("cannot read the lifecycle row (exit {rc}): {why}")),
    }
}

/// Close the decision bead of ask `id` when its ask is closed; `false` when there is no ask.
pub fn settle_ask(
    m: &mut dyn Machine,
    bd: &mut dyn Bd,
    id: &str,
    account: Option<&str>,
) -> Result<bool, String> {
    let Some(ask) = shown_ask(m, id)? else {
        return Ok(false);
    };
    let state = s(&ask, "state");
    if state == "OPEN" {
        return Ok(true);
    }
    bd.close(
        id,
        &with_account(ask_reason(&state, &s(&ask, "quote")), account),
    )?;
    Ok(true)
}

/// The store close owed for ask `id` once its ask row is closed: `None` when there is no ask.
/// `said` is a closer's reason the record does not carry.
pub fn owed_ask_close(
    m: &mut dyn Machine,
    id: &str,
    said: Option<&str>,
) -> Result<Option<(String, String)>, String> {
    let Some(ask) = shown_ask(m, id)? else {
        return Ok(None);
    };
    let state = s(&ask, "state");
    if state == "OPEN" {
        return Err("the ask is still open".into());
    }
    Ok(Some((
        id.to_string(),
        with_account(ask_reason(&state, &s(&ask, "quote")), said),
    )))
}

/// Close epic `id` in bd with `reason` when every child is terminal; refused otherwise.
pub fn settle_epic(m: &mut dyn Machine, bd: &mut dyn Bd, id: &str, reason: &str) -> Answer {
    let kids = match plan(m, &["children", "--ids", id]) {
        Ok(k) => k,
        Err(e) => return cannot(e),
    };
    let ids: Vec<String> = kids.iter().map(|k| s(k, "id")).collect();
    let recs = match records_of(m, &ids) {
        Ok(r) => r,
        Err(e) => return cannot(e),
    };
    let pending: Vec<String> = kids
        .iter()
        .filter(|k| match recs.get(&s(k, "id")) {
            Some((st, _)) => !terminal(st),
            None => !rowless_closed(k),
        })
        .map(|k| s(k, "id"))
        .collect();
    if !pending.is_empty() {
        return Answer {
            code: REFUSED,
            stderr: format!(
                "spira-lc close-epic: {id} has children not yet terminal: {}\n",
                pending.join(", ")
            ),
            ..Default::default()
        };
    }
    match bd.close(id, reason) {
        Ok(()) => Answer::code(APPLIED),
        Err(e) => Answer {
            code: CANNOT_TELL,
            stderr: format!("spira-lc close-epic: bd close {id} failed: {}\n", e.trim()),
            ..Default::default()
        },
    }
}

/// A bead no control-plane record or ask owns (an alert, an insight, an ask filed before asks
/// had records): bd's status is its only state, so the caller's close or reopen is written as given.
pub fn close_unowned(bd: &mut dyn Bd, id: &str, reason: &str) -> Result<(), String> {
    bd.close(id, reason)
}

pub fn reopen_unowned(bd: &mut dyn Bd, id: &str) -> Result<(), String> {
    bd.reopen(id)
}

/// `reconcile-asks [--apply] [<id>...]` — the ask half of reconcile-content alone.
pub fn reconcile_asks(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let apply = args.iter().any(|a| a == "--apply");
    if let Some(bad) = args.iter().find(|a| a.starts_with('-') && *a != "--apply") {
        return usage(&format!(
            "reconcile-asks [--apply] [<ask-id>...] (unknown flag {bad})"
        ));
    }
    let only: Vec<String> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .cloned()
        .collect();
    // One unreadable half never holds back what the other found.
    let mut unread = Vec::new();
    let mut or_unread = |e: String| unread.push(e);
    let mut named = Vec::new();
    let among = (!only.is_empty()).then_some(only.as_slice());
    let mut closes = closed_asks(m, among, None, &mut named).unwrap_or_else(|e| {
        or_unread(e);
        Vec::new()
    });
    let listed = (!only.is_empty()).then(BTreeSet::new);
    let withdrawals = moot_asks(m, named, listed.as_ref()).unwrap_or_else(|e| {
        or_unread(e);
        Vec::new()
    });
    let (mut lines, mut code) = (Vec::new(), APPLIED);
    if apply {
        let w = withdraw(m, &withdrawals);
        lines = w.lines;
        if w.failed {
            code = CANNOT_TELL;
        }
        match beads_of(m, w.ended, None) {
            Ok(beads) => closes.extend(beads),
            Err(e) => or_unread(e),
        }
    } else {
        lines.extend(withdrawals.iter().map(would_withdraw));
    }
    for c in &closes {
        if !apply {
            lines.push(format!("would close {}", c.id));
            continue;
        }
        match bd.close(&c.id, &c.reason) {
            Ok(()) => lines.push(format!("closed {}", c.id)),
            Err(e) => {
                lines.push(format!("FAILED {}: {}", c.id, e.trim()));
                code = CANNOT_TELL;
            }
        }
    }
    lines.push(format!(
        "reconcile-asks: {} closed asks with an open bead{}",
        closes.len(),
        if apply {
            ""
        } else {
            " (dry run; --apply to write)"
        }
    ));
    let mut a = Answer::out(code, lines.join("\n"));
    if !unread.is_empty() {
        a.code = CANNOT_TELL;
        a.stderr = unread
            .iter()
            .map(|e| format!("spira-lc reconcile-asks: {e}\n"))
            .collect();
    }
    a
}
