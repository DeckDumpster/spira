//! The round's verbs on the control store, and the writes no machine event carries, each
//! answering as its dolt path does: `cut`, `land`, `event batch|delivery`, `show-batch`,
//! `batches-of`, `batch-progress`, `set-repo`, `dep-add`, `dep-remove` and
//! `delete-bead-row`.

use std::collections::BTreeMap;

use lifecycle::batch::{BatchEvent, BatchEventKind, BatchState};
use lifecycle::delivery::{DeliveryEvent, DeliveryEventKind, DeliveryRow, DeliveryState};
use serde_json::{json, Value};
use state_store::{Backend, Request};

use super::{cannot_tell, number, Call};
use crate::callers::NO_ROW;
use crate::control::records::ClaimInputs;
use crate::control::store::{Carrier, Cut, Edge, Ran, RepoSet, Store, Turned};
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &[
    "cut",
    "land",
    "show-batch",
    "batches-of",
    "batch-progress",
    "set-repo",
    "set-claim-inputs",
    "set-carrier",
    "dep-add",
    "dep-remove",
    "delete-bead-row",
];

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let rest = &args[1..];
    match args.first().map(String::as_str) {
        Some("cut") => cut(store, rest, call),
        Some("land") => land(store, rest, call),
        Some("show-batch") => show_batch(store, rest),
        Some("batches-of") => batches_of(store, rest),
        Some("batch-progress") => batch_progress(store, rest, call),
        Some("set-repo") => set_repo(store, rest, call),
        Some("set-claim-inputs") => set_claim_inputs(store, rest, call),
        Some("set-carrier") => set_carrier(store, rest, call),
        Some("dep-add") => edge(store, "dep-add", rest, call),
        Some("dep-remove") => edge(store, "dep-remove", rest, call),
        Some("delete-bead-row") => delete_row(store, rest, call),
        other => (
            CANNOT_TELL,
            format!("{other:?} is not a control-store verb"),
        ),
    }
}

/// A machine step's or cascade's answer: the summary when it ran, the refusal when it did not.
pub(super) fn answered(
    ran: state_store::Result<Ran>,
    summary: impl FnOnce(&[bool]) -> Value,
) -> (i32, String) {
    match ran {
        Ok(Ran::Done { applied, .. }) => {
            let code = if applied.iter().all(|a| *a) {
                0
            } else {
                REFUSED
            };
            (code, summary(&applied).to_string())
        }
        Ok(Ran::Refused { refusal, .. }) => (REFUSED, format!("refused: {:?}", Some(refusal))),
        Ok(Ran::Turned(t)) => turned(t),
        Err(e) => cannot_tell(e),
    }
}

pub(super) fn turned(t: Turned) -> (i32, String) {
    match t {
        Turned::Refused(why) => (REFUSED, why),
        Turned::CannotTell(why) => (CANNOT_TELL, why),
    }
}

/// `id:tip,id:tip`; empty is no member.
pub(super) fn members(s: &str) -> Option<Vec<(String, String)>> {
    if s.is_empty() {
        return Some(Vec::new());
    }
    s.split(',')
        .map(|pair| {
            let (id, tip) = pair.split_once(':')?;
            Some((id.to_string(), tip.to_string()))
        })
        .collect()
}

/// `--round <json>`: the queue's own fields of the round, one JSON object of strings, written in
/// the txn of the step they accompany. Absent: the step carries the fields the round holds.
pub(super) fn round_fields(
    verb: &str,
    args: &[String],
) -> Result<Option<BTreeMap<String, String>>, (i32, String)> {
    let Some(text) = flag(args, "--round") else {
        return Ok(None);
    };
    serde_json::from_str(&text).map(Some).map_err(|e| {
        (
            CANNOT_TELL,
            format!("{verb}: --round must be one JSON object of strings: {e}"),
        )
    })
}

/// `cut <batch-id> --repo R --head H --base B --members "id:tip,..." --actor A [--parent P]
/// [--round <json>]`.
fn cut<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let Some(batch_id) = args.first() else {
        return (CANNOT_TELL, "cut: missing <batch-id>".into());
    };
    let (Some(repo), Some(head), Some(base), Some(members_s), Some(actor)) = (
        flag(args, "--repo"),
        flag(args, "--head"),
        flag(args, "--base"),
        flag(args, "--members"),
        flag(args, "--actor"),
    ) else {
        return (
            CANNOT_TELL,
            "cut: --repo, --head, --base, --members and --actor are all required".into(),
        );
    };
    let parent = flag(args, "--parent");
    let Some(members) = members(&members_s) else {
        return (
            CANNOT_TELL,
            "cut: --members must be \"id:tip,id:tip,...\"".into(),
        );
    };
    if members.is_empty() {
        return (
            CANNOT_TELL,
            "cut: --members must name at least one bead".into(),
        );
    }
    let spec = Cut {
        batch_id,
        repo: &repo,
        head: &head,
        base: &base,
        parent: parent.as_deref(),
        members: &members,
        actor: &actor,
        at: call.now,
    };
    let round = match round_fields("cut", args) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let ids: Vec<&str> = members.iter().map(|(id, _)| id.as_str()).collect();
    if let Some(refused) = super::unexamined_refusal(store, Some(&repo), &ids) {
        return refused;
    }
    let req = Request::new(call.request, &actor, "lc.cut");
    let ran = store
        .plan_cut(&spec)
        .and_then(|p| p.with_round(batch_id, round.as_ref()))
        .and_then(|p| store.run_planned(p, &req, "cut"));
    let ids: Vec<&String> = members.iter().map(|(id, _)| id).collect();
    answered(
        ran,
        |applied| json!({ "batch_id": batch_id, "members": ids, "applied": applied }),
    )
}

/// `--expect S --version V --actor A`, as every batch verb takes them.
pub(super) fn batch_ask(
    verb: &str,
    args: &[String],
) -> Result<(BatchState, u64, String), (i32, String)> {
    let (Some(expect), Some(version), Some(actor)) = (
        flag(args, "--expect"),
        flag(args, "--version"),
        flag(args, "--actor"),
    ) else {
        return Err((
            CANNOT_TELL,
            format!("{verb}: --expect, --version and --actor are all required"),
        ));
    };
    let Ok(version) = version.parse::<u64>() else {
        return Err((
            CANNOT_TELL,
            format!("{verb}: --version must be a non-negative integer"),
        ));
    };
    let Some(expect) = BatchState::from_str(&expect) else {
        return Err((
            CANNOT_TELL,
            format!("{verb}: unknown batch state {expect:?}"),
        ));
    };
    Ok((expect, version, actor))
}

/// `land <batch-id> --expect S --version V --actor A --sha SHA`.
fn land<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let Some(batch_id) = args.first() else {
        return (CANNOT_TELL, "land: missing <batch-id>".into());
    };
    let Some(sha) = flag(args, "--sha") else {
        return (
            CANNOT_TELL,
            "land: --expect, --version, --actor and --sha are all required".into(),
        );
    };
    let (expect, version, actor) = match batch_ask("land", args) {
        Ok(x) => x,
        Err(e) if e.1.contains("all required") => {
            return (
                CANNOT_TELL,
                "land: --expect, --version, --actor and --sha are all required".into(),
            )
        }
        Err(e) => return e,
    };
    let ev = BatchEvent {
        expect,
        version,
        kind: BatchEventKind::FastForward { sha },
        actor: actor.clone(),
    };
    let req = Request::new(call.request, &actor, "lc.land");
    let mut undelivered = Vec::new();
    let ran = store
        .plan_land(batch_id, &ev, call.now, &req)
        .and_then(|p| {
            undelivered = p.undelivered().to_vec();
            store.run_planned(p, &req, "land")
        });
    answered(ran, |applied| {
        let mut answer =
            json!({ "batch_id": batch_id, "steps": applied.len(), "applied": applied });
        // A cascade that lost its compares moved no one, so it names no one.
        if !undelivered.is_empty() && applied.iter().all(|a| *a) {
            answer["undelivered"] = json!(undelivered);
        }
        answer
    })
}

/// `event batch|delivery <key> --expect S --version N --actor A --kind <json> [--round <json>]`,
/// once `event` has checked the flags common to every machine. `--round` is a batch's only.
#[allow(clippy::too_many_arguments)]
pub(super) fn event<B: Backend>(
    store: &Store<B>,
    machine: &str,
    key: &str,
    expect: &str,
    version: u64,
    actor: &str,
    kind_json: &str,
    round: Option<&BTreeMap<String, String>>,
    call: &Call,
) -> (i32, String) {
    let req = Request::new(call.request, actor, "lc.event");
    if round.is_some() && machine != "batch" {
        return (
            CANNOT_TELL,
            format!("event: --round is a batch's fields, not a {machine}'s"),
        );
    }
    let ran = match machine {
        "batch" => {
            let Some(expect) = BatchState::from_str(expect) else {
                return (
                    CANNOT_TELL,
                    format!("event: unknown batch state {expect:?}"),
                );
            };
            let kind: BatchEventKind = match serde_json::from_str(kind_json) {
                Ok(k) => k,
                Err(e) => {
                    return (
                        CANNOT_TELL,
                        format!("event: --kind did not parse as a batch event: {e}"),
                    )
                }
            };
            if let BatchEventKind::Failed { suite, n } = &kind {
                if let Err(e) = crate::mending::check_widths(key, *n, suite) {
                    return e;
                }
                match store.mending(key, *n, suite) {
                    Ok(Some(_)) => {
                        return (0, format!("already recorded: {suite} failed in pass {n}"))
                    }
                    Ok(None) => {}
                    Err(e) => return cannot_tell(e),
                }
            }
            let ev = BatchEvent {
                expect,
                version,
                kind,
                actor: actor.into(),
            };
            store.batch_event_with(key, &ev, call.now, &req, round)
        }
        _ => {
            let Some(expect) = DeliveryState::from_str(expect) else {
                return (
                    CANNOT_TELL,
                    format!("event: unknown delivery state {expect:?}"),
                );
            };
            let kind: DeliveryEventKind = match serde_json::from_str(kind_json) {
                Ok(k) => k,
                Err(e) => {
                    return (
                        CANNOT_TELL,
                        format!("event: --kind did not parse as a delivery event: {e}"),
                    )
                }
            };
            let ev = DeliveryEvent {
                expect,
                version,
                kind,
                actor: actor.into(),
            };
            store.delivery_event(key, &ev, call.now, &req)
        }
    };
    match ran {
        Ok(Ran::Done { applied, .. }) if applied.iter().all(|a| *a) => (0, String::new()),
        Ok(Ran::Done { .. }) => (REFUSED, "refused: lost the race to another writer".into()),
        other => answered(other, |_| Value::Null),
    }
}

/// A delivery as `show` renders it: a SQL row.
pub(super) fn delivery_view(d: &DeliveryRow) -> Value {
    json!({
        "bead_id": d.bead_id,
        "mode": d.mode.as_str(),
        "state": d.state.as_str(),
        "batch_id": d.batch_id,
        "pr": number(d.pr.map(|p| p as i64)),
        "merge_sha": d.merge_sha,
        "version": number(Some(d.version as i64)),
    })
}

/// `show-batch <batch-id>`: the round's row, or exit 1 with `{}`.
fn show_batch<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "show-batch: missing <batch-id>".into());
    };
    let read = || -> state_store::Result<Option<Value>> {
        let Some((_, rec)) = store.batch(id)? else {
            return Ok(None);
        };
        let row = &rec.value.row;
        let progress = store.progress(&row.repo, id)?;
        Ok(Some(json!({
            "batch_id": row.batch_id,
            "repo": row.repo,
            "state": row.state.as_str(),
            "parent": row.parent,
            "head": row.head,
            "base": row.base,
            "run": row.run,
            "reason": row.reason,
            "pass": row.pass,
            "phase": row.phase.map(|p| p.as_str()),
            "progress": progress,
            "version": row.version,
        })))
    };
    match read() {
        Ok(Some(v)) => (0, v.to_string()),
        Ok(None) => (1, "{}".into()),
        Err(e) => cannot_tell(e),
    }
}

/// `batches-of <bead-id>`: the unfinished rounds naming it, ready to feed `eject-member`.
fn batches_of<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "batches-of: missing <bead-id>".into());
    };
    match store.batches_of(id) {
        Ok(rows) => {
            let out: Vec<Value> = rows
                .iter()
                .map(|r| {
                    json!({
                        "batch_id": r.batch_id,
                        "state": r.state.as_str(),
                        "version": r.version.to_string(),
                    })
                })
                .collect();
            (0, Value::Array(out).to_string())
        }
        Err(e) => cannot_tell(e),
    }
}

/// `batch-progress <batch-id> --json <object>`: the running pass's counts beside the round. A
/// round that does not exist takes none, as the dolt path's update of no row answers.
fn batch_progress<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let Some(id) = args.first() else {
        return (CANNOT_TELL, "batch-progress: missing <batch-id>".into());
    };
    let Some(body) = flag(args, "--json") else {
        return (CANNOT_TELL, "batch-progress: the payload is missing".into());
    };
    let progress = match serde_json::from_str::<Value>(&body) {
        Ok(v) if v.is_object() => v,
        _ => {
            return (
                CANNOT_TELL,
                "batch-progress: stdin must be one JSON object".into(),
            )
        }
    };
    let req = Request::new(call.request, "batch-progress", "lc.batch-progress");
    let set = || -> state_store::Result<()> {
        if let Some((_, rec)) = store.batch(id)? {
            store.set_progress(&rec.value.row.repo, id, progress, &req)?;
        }
        Ok(())
    };
    match set() {
        Ok(()) => (0, String::new()),
        Err(e) => cannot_tell(e),
    }
}

/// The refusal for a repo change on a record a session is working.
fn working_refusal(id: &str) -> String {
    format!("set-repo: {id} is WORKING in a worktree of its current repo; release the claim first (spira-lc unclaim {id} <actor>), then change the repo label")
}

/// `set-repo <bead-id> <repo>|--clear [--only-if <repo>]`.
fn set_repo<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let (Some(id), Some(target)) = (args.first(), args.get(1)) else {
        return (
            CANNOT_TELL,
            "set-repo: usage: set-repo <bead-id> <repo>|--clear [--only-if <repo>]".into(),
        );
    };
    let prefix = match call.inputs.row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: set-repo: {e}")),
    };
    if !crate::cutover::is_row_key(&prefix, id) {
        return (CANNOT_TELL, format!("set-repo: {id:?} is not a bead id"));
    }
    let only_if = flag(args, "--only-if");
    let repo = (target != "--clear").then_some(target.as_str());
    let req = Request::new(call.request, "set-repo", "lc.set-repo");
    match store.set_repo(id, repo, only_if.as_deref(), &req) {
        Ok(RepoSet::NoRecord) => (0, format!("set-repo: {id} has no lifecycle row")),
        Ok(RepoSet::NotNamed) => (
            0,
            format!(
                "set-repo: {id} does not name {}; unchanged",
                only_if.unwrap_or_default()
            ),
        ),
        Ok(RepoSet::Working) => (1, working_refusal(id)),
        Ok(RepoSet::Set) => (0, format!("set-repo: {id} -> {}", repo.unwrap_or("(none)"))),
        Err(e) => cannot_tell(e),
    }
}

fn values(args: &[String], name: &str) -> Vec<String> {
    args.windows(2)
        .filter(|w| w[0] == name)
        .map(|w| w[1].clone())
        .collect()
}

/// `set-claim-inputs <bead-id> [--parent P] [--block ID]... [--label L]... [--only-if-unset]`: the whole set the
/// record's `claim` holds from now on. No record is answered 1 and none is made.
fn set_claim_inputs<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let prefix = match call.inputs.row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: set-claim-inputs: {e}")),
    };
    let Some(id) = args
        .first()
        .filter(|id| crate::cutover::is_row_key(&prefix, id))
    else {
        return (
            CANNOT_TELL,
            "set-claim-inputs: takes <bead-id> [--parent P] [--block ID]... [--label L]...".into(),
        );
    };
    let inputs = ClaimInputs {
        blocks: values(args, "--block"),
        parent: flag(args, "--parent"),
        labels: values(args, "--label"),
    };
    let req = Request::new(call.request, "set-claim-inputs", "lc.set-claim-inputs");
    if args.iter().any(|a| a == "--only-if-unset") {
        return match store.set_claim_inputs_if_unset(id, inputs, &req) {
            Ok(Some(true)) => (0, String::new()),
            Ok(Some(false)) => (0, format!("kept {id}: already written")),
            Ok(None) => (
                NO_ROW,
                format!("set-claim-inputs: {id} has no lifecycle record"),
            ),
            Err(e) => cannot_tell(e),
        };
    }
    match store.set_claim_inputs(id, inputs, &req) {
        Ok(true) => (0, String::new()),
        Ok(false) => (
            NO_ROW,
            format!("set-claim-inputs: {id} has no lifecycle record"),
        ),
        Err(e) => cannot_tell(e),
    }
}

/// `set-carrier <member>... (--by <integration-id> | --clear) [--only-if-unset]`: each member's
/// record names the integration carrying it, or none. A member with no record is named and the
/// rest are written; with `--only-if-unset` a member already carried is answered `kept <id>`.
fn set_carrier<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let members: Vec<&String> = args.iter().take_while(|a| !a.starts_with("--")).collect();
    let by = flag(args, "--by");
    let clear = args.iter().any(|a| a == "--clear");
    let only_if_unset = args.iter().any(|a| a == "--only-if-unset");
    let prefix = match call.inputs.row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: set-carrier: {e}")),
    };
    if members.is_empty()
        || by.is_some() == clear
        || members
            .iter()
            .any(|m| !crate::cutover::is_row_key(&prefix, m))
    {
        return (
            CANNOT_TELL,
            "set-carrier: takes <member>... (--by <integration-id> | --clear) [--only-if-unset]"
                .into(),
        );
    }
    let req = Request::new(call.request, "set-carrier", "lc.set-carrier");
    let (mut missing, mut kept) = (Vec::new(), Vec::new());
    for m in members {
        match store.set_carrier(m, by.as_deref(), only_if_unset, &req) {
            Ok(Carrier::Set) => {}
            Ok(Carrier::Kept) => kept.push(format!("kept {m}")),
            Ok(Carrier::NoRecord) => missing.push(m.as_str()),
            Err(e) => return cannot_tell(e),
        }
    }
    let kept = kept.join("\n");
    if missing.is_empty() {
        (0, kept)
    } else {
        (
            NO_ROW,
            format!(
                "set-carrier: no lifecycle record for {}\n{kept}",
                missing.join(" ")
            )
            .trim_end()
            .to_string(),
        )
    }
}

/// `dep-add <id> <depends-on-id> [--type T]` and `dep-remove <id> <depends-on-id>`: the
/// prerequisite enters or leaves the record's readiness. Only a `blocks` edge blocks, so an
/// edge re-added under another type no longer does.
fn edge<B: Backend>(store: &Store<B>, verb: &str, args: &[String], call: &Call) -> (i32, String) {
    let prefix = match call.inputs.row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {verb}: {e}")),
    };
    let is_key = |x: &str| crate::cutover::is_row_key(&prefix, x);
    let (id, dep) = match (args.first(), args.get(1)) {
        (Some(id), Some(dep)) if is_key(id) && is_key(dep) => (id, dep),
        _ => {
            return (
                CANNOT_TELL,
                format!("{verb}: takes <bead-id> <depends-on-id>"),
            )
        }
    };
    let blocks = verb == "dep-add" && flag(args, "--type").is_none_or(|t| t == "blocks");
    let edge = if blocks { Edge::Blocks } else { Edge::Unblocks };
    let req = Request::new(call.request, verb, &format!("lc.{verb}"));
    match store.set_edge(id, dep, edge, &req) {
        Ok(_) => (0, String::new()),
        Err(e) => cannot_tell(e),
    }
}

/// `delete-bead-row <bead-id>`: `drop-row` has already judged the bead a kind with no
/// lifecycle, so the record goes now rather than waiting for the planning plane to close it.
fn delete_row<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let prefix = match call.inputs.row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: delete-bead-row: {e}")),
    };
    let Some(id) = args
        .first()
        .filter(|id| crate::cutover::is_row_key(&prefix, id))
    else {
        return (CANNOT_TELL, "delete-bead-row: takes <bead-id>".into());
    };
    let req = Request::new(call.request, "drop-row", "lc.delete-bead-row");
    match store.delete(id, false, &req) {
        Ok(_) => (0, String::new()),
        Err(e) => cannot_tell(e),
    }
}

/// How many rounds `list --batches` shows when no scope is given, newest first.
const BATCHES_SHOWN: usize = 8;

/// `list --batches [--batch ID | --window SECS | --after ID --limit N]`: the rounds with their
/// members, ejections (and, once the queue has recorded them, who ejected each as `queue_ejected`), passes and last event, as the ops pane reads them; a page in id order. A member's title is the planning plane's,
/// joined by the planning reader (`plan::with_planning_fields`).
pub(super) fn list_batches<B: Backend>(
    store: &Store<B>,
    args: &[String],
    call: &Call,
) -> (i32, String) {
    let only = flag(args, "--batch");
    let window = flag(args, "--window").and_then(|w| w.parse::<i64>().ok());
    let page = match spira_lc::page(args) {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: list --batches: {e}")),
    };
    let read = || -> state_store::Result<Vec<Value>> {
        let mut rounds: Vec<_> = match (&page, &only, window) {
            (Some((after, limit)), _, _) => {
                store.batches_page(after.as_deref(), limit.unwrap_or(usize::MAX))?
            }
            (None, Some(id), _) => store.batch(id)?.into_iter().collect(),
            (None, None, Some(w)) => {
                let mut rows = store.batches_opened_since(call.now - w, usize::MAX)?;
                for open in store.open_batches()? {
                    if !rows.iter().any(|(k, _)| *k == open.0) {
                        rows.push(open);
                    }
                }
                rows
            }
            (None, None, None) => store.newest_batches(BATCHES_SHOWN)?,
        }
        .into_iter()
        .map(|(_, r)| r.value)
        .collect();
        match &page {
            Some((_, limit)) => {
                rounds.sort_by(|a, b| a.row.batch_id.cmp(&b.row.batch_id));
                rounds.truncate(limit.unwrap_or(usize::MAX));
            }
            None => {
                rounds.sort_by(|a, b| {
                    (b.opened_at, &b.row.batch_id).cmp(&(a.opened_at, &a.row.batch_id))
                });
                if only.is_none() && window.is_none() {
                    rounds.truncate(BATCHES_SHOWN);
                }
            }
        }
        let mut out = Vec::new();
        for r in rounds {
            let row = &r.row;
            let id = row.batch_id.as_str();
            let Some(events) = &r.batch_events else {
                return Err(state_store::Error::Backend(format!(
                    "{} keeps no `batch_events`: the store predates migration 6 (sp-aiti78)",
                    crate::control::keys::batch(&row.repo, id)
                )));
            };
            let folded: Vec<Value> = events["fetched"].as_array().cloned().unwrap_or_default();
            let (passes, since) = crate::passes::fold(&folded);
            let mut members: Vec<Value> = r
                .members
                .iter()
                .map(|m| {
                    json!({ "batch_id": id, "bead_id": m.bead_id, "outcome": null, "tip": m.tip })
                })
                .collect();
            members.sort_by(|a, b| a["bead_id"].as_str().cmp(&b["bead_id"].as_str()));
            let ejected: Vec<Value> = folded
                .iter()
                .filter(|e| e["event"] == "Eject")
                .map(|e| {
                    let e = &e["evidence"]["Eject"];
                    json!({ "batch_id": id, "bead_id": e["bead_id"], "reason": e["reason"] })
                })
                .collect();
            let last_at = events["last_at"].as_i64();
            let mut pr: Option<u64> = None;
            for m in &r.members {
                let delivery = store.delivery(&m.bead_id)?;
                if let Some(d) = delivery.filter(|d| d.value.batch_id.as_deref() == Some(id)) {
                    pr = pr.max(d.value.pr);
                }
            }
            let queue_ejected: Vec<Value> = {
                let kv = |k: &str| r.round.get(k).map_or("", String::as_str);
                kv("ejected")
                    .split_whitespace()
                    .zip(kv("ejected_by").split_whitespace())
                    .map(|(bead_id, by)| json!({ "bead_id": bead_id, "by": by }))
                    .collect()
            };
            let mut shown = json!({
                "batch_id": id,
                "repo": row.repo,
                "state": row.state.as_str(),
                "parent": row.parent,
                "pr": pr,
                "reason": row.reason,
                "pass": row.pass.to_string(),
                "phase": row.phase.map(|p| p.as_str()),
                "progress": store.progress(&row.repo, id)?,
                "opened_at": r.opened_at.to_string(),
                "version": row.version.to_string(),
                "head": row.head,
                "base": row.base,
                "run": row.run,
                "members": members,
                "ejected": ejected,
                // The dolt path reads opened_at as text, so its fallback never applies.
                "phase_since": since,
                "last_pass": passes.last().cloned(),
                "passes": passes,
                "last_at": number(last_at),
            });
            if !queue_ejected.is_empty() {
                shown["queue_ejected"] = Value::Array(queue_ejected);
            }
            if !r.round.is_empty() {
                shown["round"] = json!(r.round);
            }
            out.push(shown);
        }
        Ok(out)
    };
    match read() {
        Ok(rows) => (
            0,
            serde_json::to_string_pretty(&Value::Array(rows)).unwrap_or_default(),
        ),
        Err(e) => cannot_tell(e),
    }
}

/// `list --delivery [--state S] [--after ID] [--limit N]`: deliveries in id order, each with
/// when it entered its state. One bounded read per page: the state filter is the store's state
/// index, and `entered_at` is read from the delivery's own record, never from its history. A
/// record without `entered` is a store that missed its migration: an error, not a history read.
pub(super) fn list_delivery<B: Backend>(store: &Store<B>, args: &[String]) -> (i32, String) {
    let state = flag(args, "--state");
    let (after, limit) = match spira_lc::page(args) {
        Ok(p) => p.unwrap_or_default(),
        Err(e) => return (CANNOT_TELL, format!("cannot tell: list: {e}")),
    };
    let states: Option<Vec<DeliveryState>> = state
        .as_deref()
        .map(|s| DeliveryState::from_str(s).into_iter().collect());
    let read = || -> state_store::Result<Vec<Value>> {
        let page = store.deliveries_page(states.as_deref(), after.as_deref(), limit)?;
        let mut out = Vec::with_capacity(page.len());
        for (d, entered) in page {
            let d = d.value;
            let Some(entered) = entered else {
                return Err(state_store::Error::Backend(format!(
                    "{} keeps no `entered`: the store predates migration 2 (sp-8ugeek)",
                    crate::control::keys::delivery(&d.bead_id)
                )));
            };
            let mut v = delivery_view(&d);
            if let Value::Object(o) = &mut v {
                o.insert("entered_at".into(), number(entered));
            }
            out.push(v);
        }
        Ok(out)
    };
    match read() {
        Ok(rows) => (
            0,
            serde_json::to_string_pretty(&Value::Array(rows)).unwrap_or_default(),
        ),
        Err(e) => cannot_tell(e),
    }
}

/// A blocking prerequisite still blocks while its own record is live; one landed, retired or
/// never recorded blocks nothing, as the dolt path's join on live rows reads it.
pub(super) fn still_blocking(state: Option<lifecycle::bead::BeadState>) -> bool {
    state.is_some_and(|s| !s.is_terminal())
}
