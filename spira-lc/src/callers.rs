//! The caller verbs (DESIGN.md §2): the one-call operations every harness caller used to get
//! from three sourced shell libraries — `lc.sh` (holds, releases, drops, the bulk lists),
//! `lc-delivery.sh` (the pr/push delivery exits) and `lifecycle-cert.sh` (a gate verdict
//! onto the bead machine). Each verb is a composition of the primitive `show` / `list` /
//! `event` verbs: it reads the row, reasons from that one read, and applies
//! one event under the row's own compare-and-swap, exactly as the shell did.
//!
//! lc-serve answers them (composed.rs), with their bd half, against its own connection; the
//! CLI is their client. The one verb that needs git (`deliver pr-merged`'s merge-tree proof,
//! and `content-on-base`) stays with the caller, in the caller's checkout — never the service
//! user.
//!
//! There is no off mode (sp-v62vn): every verb reaches the machine.

use std::collections::BTreeMap;

use lifecycle::bead::{
    BeadEventKind, BeadState, BreakGlass, DispositionStatus, DwarfPhase, HoldKind,
};
use lifecycle::certify_answer::{CertifyAnswer, CertifyCause, CertifyResult};
use lifecycle::reason::{DropReason, GateRedReason, HoldCause, ReturnedReason};
use serde_json::Value;
use spira_store::lc_state;

/// Exit codes, the shell library's own: 0 applied · 1 no row · 2 cannot tell · 3 refused.
pub const APPLIED: i32 = 0;
pub const NO_ROW: i32 = lifecycle::certify_answer::EXIT_NO_ROW;
pub const CANNOT_TELL: i32 = 2;
pub const REFUSED: i32 = 3;

/// The primitive verbs, however they are reached (socket, direct connection, a test's
/// in-memory machine). `args` is exactly the argv `spira-lc` would be given.
pub trait Machine {
    fn call(&mut self, args: &[String]) -> (i32, String);
}

/// What a caller verb answers.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Answer {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    /// `(verb, detail)` for `$SPIRA_RUN/lifecycle-cert.log` — certify/resubmit only, the
    /// log lifecycle-cert.sh kept. Written by `main`, which owns the clock and the path.
    pub cert_log: Option<Box<(String, String)>>,
    /// `(bead, reason)` store closes still owed once the answer is sent; the caller settles each
    /// through `reconcile_content::settle_owed`, and reconcile-content redrives any that fail.
    pub owed: Box<[(String, String)]>,
    /// A refusal that wrote nothing and may not hold next time: the request ledger answers one
    /// send with it, then frees the id so a later send is judged again.
    pub rejudge: bool,
    /// What the request's txns made, where it named what asked for it.
    pub made: Option<Box<state_store::asked::Made>>,
}

impl Answer {
    pub(crate) fn code(code: i32) -> Self {
        Answer {
            code,
            ..Default::default()
        }
    }
    pub(crate) fn out(code: i32, stdout: String) -> Self {
        Answer {
            code,
            stdout,
            ..Default::default()
        }
    }
    fn cert(code: i32, verb: &str, detail: String) -> Self {
        Answer {
            code,
            cert_log: Some(Box::new((verb.to_string(), detail))),
            ..Default::default()
        }
    }
}

/// Settle each owed store close after the answer is out. A failure is one line: the row is
/// terminal, so reconcile-content closes the bead on its next pass.
pub fn settle_owed_with(
    owed: &[(String, String)],
    settle: &mut dyn FnMut(&str, &str) -> Result<(), String>,
) {
    for (id, reason) in owed {
        if let Err(e) = settle(id, reason) {
            eprintln!("spira-lc close: {id}: the store close failed ({}); reconcile-content will close it", e.trim());
        }
    }
}

/// Every caller verb. These are composed verbs (composed.rs), never `dispatch`'s.
pub const VERBS: &[&str] = &[
    "hold",
    "unhold",
    "reply",
    "withdraw-ask",
    "release",
    "holder-dead",
    "drop",
    "content-on-base",
    "supersede",
    "state",
    "holds",
    "held",
    "list-held",
    "list-state",
    "deliver",
    "certify",
    "resubmit",
    "retip",
    "resubmit-submitted",
    "absolve",
    "renew",
    "phase",
    "disposition",
    "express",
    "takeover",
    "takeover-end",
];

pub fn is_verb(v: &str) -> bool {
    VERBS.contains(&v)
}

/// Run one caller verb.
pub fn run(verb: &str, args: &[String], m: &mut dyn Machine) -> Answer {
    let a = |i: usize| args.get(i).cloned().unwrap_or_default();
    let need = |n: usize| args.len() >= n && args[..n].iter().all(|s| !s.is_empty());
    match verb {
        "hold" => {
            let (pos, reason, review_by, purpose) = match hold_flags(args) {
                Ok(x) => x,
                Err(a) => return a,
            };
            if pos.len() < 2 || pos[..2].iter().any(|s| s.is_empty()) {
                return usage("hold <bead-id> <poison|ask|wait|manual> [cause] [actor] [--reason <text>] [--review-by <ISO date>] [--purpose <sequence|verify>]\n  a manual hold needs --purpose, and no other kind takes it: sequence waits for other work, verify vouches for the tip\n  a timed snooze is: hold <bead-id> wait \"snooze-until:<epoch seconds>[ explanation]\"\n  with --reason the cause is the flag and the third positional is the actor");
            }
            let at = |i: usize| pos.get(i).cloned().unwrap_or_default();
            let (cause, actor_ix) = match reason {
                Some(r) => (r, 2),
                None => (at(2), 3),
            };
            let cause = match review_by {
                Some(d) if cause.is_empty() => format!("{REVIEW_BY_PREFIX}{d}"),
                Some(d) => format!("{REVIEW_BY_PREFIX}{d} {cause}"),
                None => cause,
            };
            hold(
                m,
                &at(0),
                &at(1),
                &cause,
                purpose.as_deref(),
                &actor_or(pos.get(actor_ix), "sentinel"),
            )
        }
        "unhold" => {
            let (pos, glass) = match unhold_flags(args) {
                Ok(x) => x,
                Err(a) => return a,
            };
            if pos.len() < 2 || pos[..2].iter().any(|s| s.is_empty()) {
                return usage("unhold <bead-id> <kind> [actor] [--reason <why> --evidence <checks run on the tip> --evidence-tip <tip>]\n  lifting a verification hold (or one from before holds named a purpose) on a REWORK bead whose tip a gate or round ejected as red is break-glass: it needs all three flags");
            }
            let actor = actor_or(pos.get(2), "sentinel");
            let mut a = with_row(m, &pos[0], &actor, |_| match HoldKind::from_str(&pos[1]) {
                Some(k) => Ok(BeadEventKind::Unhold {
                    kind: k,
                    break_glass: glass,
                }),
                None => Err(unknown_kind(&pos[1])),
            });
            if a.code == REFUSED {
                a.stderr = unhold_exit(m, &pos[0], &pos[1], &actor, a.stderr);
            }
            a
        }
        "reply" => {
            if !need(2) {
                return usage("reply <bead-id> <message-id|seq:<hold event seq>> [actor]");
            }
            let message_id = a(1);
            if let Some(seq) = message_id.strip_prefix("seq:") {
                match hold_event_exists(m, &a(0), seq) {
                    Ok(true) => {}
                    Ok(false) => return Answer { code: REFUSED, stderr: format!("lc: {} has no Hold event with seq {seq} — nothing sent\n", a(0)), ..Default::default() },
                    Err(why) => return Answer { code: CANNOT_TELL, stderr: format!("cannot tell: lc: {}'s history could not be read ({why}) — nothing sent\n", a(0)), ..Default::default() },
                }
            }
            with_row(m, &a(0), &actor_or(args.get(2), "sentinel"), |_| {
                Ok(BeadEventKind::Reply {
                    message_id: message_id.clone(),
                })
            })
        }
        "withdraw-ask" => {
            if !need(1) {
                return usage("withdraw-ask <bead-id> [actor]");
            }
            with_row(m, &a(0), &actor_or(args.get(1), "sentinel"), |_| {
                Ok(BeadEventKind::AskWithdrawn)
            })
        }
        "release" => {
            if !need(1) {
                return usage("release <bead-id> [actor]");
            }
            with_row(m, &a(0), &actor_or(args.get(1), "sentinel"), |_| {
                Ok(BeadEventKind::Release)
            })
        }
        "express" => {
            if !need(1) {
                return usage("express <bead-id> [actor]");
            }
            with_row(m, &a(0), &actor_or(args.get(1), "bead"), |_| {
                Ok(BeadEventKind::Express)
            })
        }
        "takeover" => {
            if !need(3) {
                return usage("takeover <bead-id> <by> <owner>");
            }
            let (by, owner) = (a(1), a(2));
            with_row(m, &a(0), &owner, |_| {
                Ok(BeadEventKind::Takeover {
                    by: by.clone(),
                    owner: owner.clone(),
                })
            })
        }
        "takeover-end" => {
            if !need(2) {
                return usage("takeover-end <bead-id> <owner>");
            }
            let owner = a(1);
            with_row(m, &a(0), &owner, |_| {
                Ok(BeadEventKind::TakeoverEnd {
                    owner: owner.clone(),
                })
            })
        }
        "holder-dead" => {
            if !need(1) {
                return usage("holder-dead <bead-id> [actor]");
            }
            with_row(m, &a(0), &actor_or(args.get(1), "sentinel"), |_| {
                Ok(BeadEventKind::HolderDead)
            })
        }
        // DropReason is a closed enum: the one caller (slay.sh --close) is always the
        // operator's own policy call. The caller's prose stays in its own bd note.
        "drop" => {
            if !need(2) {
                return usage("drop <bead-id> <reason> [actor]");
            }
            with_row(m, &a(0), &actor_or(args.get(2), "sentinel"), |_| {
                Ok(BeadEventKind::Drop {
                    reason: DropReason::Unwanted,
                })
            })
        }
        "content-on-base" => {
            if !need(2) {
                return usage("content-on-base <bead-id> <proof> [actor]");
            }
            let proof = a(1);
            with_row(m, &a(0), &actor_or(args.get(2), "hel"), |_| {
                Ok(BeadEventKind::ContentOnBase {
                    proof: proof.clone(),
                })
            })
        }
        "supersede" => {
            if !need(2) {
                return usage("supersede <bead-id> <successor-id> [actor]");
            }
            let by = a(1);
            with_row(m, &a(0), &actor_or(args.get(2), "operator"), |_| {
                Ok(BeadEventKind::Supersede { by: by.clone() })
            })
        }
        // `state` and `holds` take `--json`: the typed answer (lc_state::HoldsAnswer), exit 0;
        // no row is exit 1 and "cannot tell" exit 2, neither printing anything on stdout. The
        // text forms are unchanged for their readers, except that a read that failed is exit 2,
        // never an empty answer (sp-cxfgj5).
        "state" | "holds" => {
            let (json, pos) = json_flag(args);
            if pos.is_empty() || pos[0].is_empty() {
                return usage(&format!("{verb} <bead-id> [--json]"));
            }
            let b = match typed_show(m, &pos[0]) {
                Ok(b) => b,
                Err(rc) if rc == NO_ROW && verb == "holds" && !json => return Answer::code(0),
                Err(rc) => return cannot_read(rc, verb, &pos[0]),
            };
            if json {
                Answer::out(
                    0,
                    serde_json::to_string(&lc_state::HoldsAnswer::of(&b)).unwrap_or_default(),
                )
            } else if verb == "state" {
                Answer::out(0, b.state.as_str().into())
            } else {
                Answer::out(
                    0,
                    b.holds
                        .iter()
                        .map(|h| h.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
            }
        }
        "held" => {
            if !need(2) {
                return usage("held <bead-id> <kind>");
            }
            let Some(kind) = lc_state::hold_kind(&a(1)) else {
                return Answer::code(1);
            };
            match typed_show(m, &a(0)) {
                Ok(b) if b.held(kind) => Answer::code(0),
                Ok(_) | Err(NO_ROW) => Answer::code(1),
                Err(rc) => cannot_read(rc, verb, &a(0)),
            }
        }
        "list-held" => {
            if !need(1) {
                return usage("list-held <kind>");
            }
            list(
                m,
                &["list".into(), "--live".into(), "--hold".into(), a(0)],
                |r| s(r, "bead_id"),
            )
        }
        "list-state" => {
            if !need(1) {
                return usage("list-state <state>");
            }
            list(m, &["list".into(), "--state".into(), a(0)], |r| {
                format!(
                    "{}\t{}\t{}",
                    s(r, "bead_id"),
                    s(r, "lease_until"),
                    holds_of(r.get("holds")).join(",")
                )
            })
        }
        "deliver" => deliver(args, m),
        "certify" => {
            if !need(3) {
                return usage("certify <bead-id> <tip> <pass|red|infra|nothing|rejudged|rejudge-red> [detail] [actor] [step] [message] [deny] [run-started]");
            }
            let red_at = RedAt {
                step: a(5),
                message: a(6),
                deny: a(7),
                started: a(8),
            };
            certify(
                m,
                &a(0),
                &a(1),
                &a(2),
                &a(3),
                &actor_or(args.get(4), "lifecycle-cert"),
                &red_at,
            )
        }
        "resubmit" => {
            if !need(2) {
                return usage("resubmit <bead-id> <tip> [actor]");
            }
            resubmit(m, &a(0), &a(1), &actor_or(args.get(2), "lifecycle-cert"))
        }
        "resubmit-submitted" => {
            if !need(2) {
                return usage("resubmit-submitted <bead-id> <tip> [actor]");
            }
            resubmit_submitted(m, &a(0), &a(1), &actor_or(args.get(2), "lifecycle-cert"))
        }
        "retip" => {
            if !need(2) {
                return usage(
                    "retip <bead-id> <tip> <actor> <reason> <evidence> <evidence-tip>\n\
                     retip moves only the lifecycle row's recorded tip; the spira/<bead-id> branch ref is not moved. \
                     `queue resubmit` moves both the ref and the row.",
                );
            }
            let glass = BreakGlass {
                reason: a(3),
                evidence: a(4),
                evidence_tip: a(5),
            };
            retip(m, &a(0), &a(1), &a(2), glass)
        }
        "absolve" => {
            if !need(3) {
                return usage(
                    "absolve <bead-id> <tip> <actor> <reason> <evidence> <evidence-tip>\n\
                     <evidence-tip> must equal <tip>, the item's exact red tip.",
                );
            }
            let glass = BreakGlass {
                reason: a(3),
                evidence: a(4),
                evidence_tip: a(5),
            };
            absolve(m, &a(0), &a(1), &a(2), glass)
        }
        "renew" => renew(m, args),
        "phase" => phase(m, args),
        "disposition" => disposition(m, args),
        other => usage(&format!("unknown caller verb {other:?}")),
    }
}

/// The reason prefix the bead-sweep reads as a manual hold's review date.
pub(crate) const REVIEW_BY_PREFIX: &str = "review-by:";

/// Split `--reason` / `--evidence` / `--evidence-tip` out of an unhold's argv.
fn unhold_flags(args: &[String]) -> Result<(Vec<String>, BreakGlass), Answer> {
    let (mut pos, mut glass) = (Vec::new(), BreakGlass::default());
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--reason" | "--evidence" | "--evidence-tip" => {
                let Some(v) = it.next().filter(|v| !v.is_empty()) else {
                    return Err(usage(&format!("unhold: {x} needs a value")));
                };
                match x.as_str() {
                    "--reason" => glass.reason = v.clone(),
                    "--evidence" => glass.evidence = v.clone(),
                    _ => glass.evidence_tip = v.clone(),
                }
            }
            _ => pos.push(x.clone()),
        }
    }
    Ok((pos, glass))
}

type HoldArgs = (Vec<String>, Option<String>, Option<String>, Option<String>);

/// Split `--reason` / `--review-by` / `--purpose` out of a hold's argv; what remains is positional.
fn hold_flags(args: &[String]) -> Result<HoldArgs, Answer> {
    let (mut pos, mut reason, mut review_by, mut purpose) = (Vec::new(), None, None, None);
    let mut it = args.iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--reason" | "--review-by" | "--purpose" => {
                let Some(v) = it.next().filter(|v| !v.is_empty()) else {
                    return Err(usage(&format!("hold: {x} needs a value")));
                };
                if x == "--reason" {
                    reason = Some(v.clone());
                } else if x == "--purpose" {
                    purpose = Some(v.clone());
                } else if !is_iso_date(v) {
                    return Err(Answer { code: REFUSED, stderr: format!("lc: --review-by {v:?} is not an ISO date (YYYY-MM-DD[THH:MM:SSZ]); no hold was applied\n"), ..Default::default() });
                } else {
                    review_by = Some(v.clone());
                }
            }
            _ => pos.push(x.clone()),
        }
    }
    Ok((pos, reason, review_by, purpose))
}

pub(crate) fn is_iso_date(v: &str) -> bool {
    let b = v.as_bytes();
    let digits = |at: &[usize]| at.iter().all(|&i| b[i].is_ascii_digit());
    let num = |r: std::ops::Range<usize>| v[r].parse::<u8>().unwrap_or(u8::MAX);
    (b.len() == 10 || b.len() == 20)
        && digits(&[0, 1, 2, 3, 5, 6, 8, 9])
        && b[4] == b'-'
        && b[7] == b'-'
        && (1..=12).contains(&num(5..7))
        && (1..=31).contains(&num(8..10))
        && (b.len() == 10
            || (b[10] == b'T'
                && b[13] == b':'
                && b[16] == b':'
                && b[19] == b'Z'
                && digits(&[11, 12, 14, 15, 17, 18])
                && num(11..13) < 24
                && num(14..16) < 60
                && num(17..19) < 60))
}

/// A refused unhold's text with what the hold waits on and the command that lifts it, as the
/// row now stands. A refusal this does not recognise comes back as it was.
fn unhold_exit(m: &mut dyn Machine, id: &str, kind: &str, actor: &str, refusal: String) -> String {
    let said = refusal.trim_end();
    if said.starts_with("refused: Terminal") {
        return format!("{said}\nlc: {id} is closed (its terminal state): it holds nothing to lift — nothing sent\n");
    }
    if said.starts_with("refused: AwaitingReply") {
        let since = show(m, id)
            .ok()
            .map(|v| bead_field(&v, "ask_since"))
            .filter(|t| !t.is_empty() && t != "null")
            .map_or(String::new(), |t| format!(" since {t} (epoch seconds)"));
        let reply = match newest_hold_seq(m, id, "ask") {
            Some(seq) => format!("spira-lc reply {id} seq:{seq}"),
            None => format!("spira-lc reply {id} seq:<N> (N is the seq of the newest Hold event of kind ask in `spira-lc history {id}`)"),
        };
        return format!("{said}\nlc: {id} waits on the operator's answer to its ask{since}; an unhold does not lift an ask\nlc: record the answer: {reply}\nlc: or, if the ask is moot: spira-lc withdraw-ask {id}\n");
    }
    if said.contains("BreakGlassIncomplete") {
        let tip = show(m, id)
            .ok()
            .map(|v| bead_field(&v, "ejected_red_tip"))
            .filter(|t| !t.is_empty() && t != "null");
        let tip = tip.unwrap_or_else(|| "<tip>".into());
        return format!("{said}\nlc: this is a verification hold on the tip a round ejected red, {tip}; lifting it needs --reason, --evidence and --evidence-tip\nlc: spira-lc unhold {id} {kind} {actor} --reason <why> --evidence <checks run on the tip> --evidence-tip {tip}\n");
    }
    refusal
}

/// The seq of the newest applied Hold event of `kind` in the bead's history, or None when the
/// history cannot be read or holds none.
fn newest_hold_seq(m: &mut dyn Machine, id: &str, kind: &str) -> Option<String> {
    let (rc, out) = m.call(&[
        "history".into(),
        id.into(),
        "--machine".into(),
        "bead".into(),
    ]);
    if rc != 0 {
        return None;
    }
    let v: Value = serde_json::from_str(out.trim()).ok()?;
    v.as_array()?
        .iter()
        .rev()
        .find(|r| {
            s(r, "event") == "Hold"
                && r["evidence"]["Hold"]["kind"]
                    .as_str()
                    .is_some_and(|k| k.eq_ignore_ascii_case(kind))
        })
        .map(|r| s(r, "seq"))
}

/// Whether the bead's history has a Hold event at `seq`. Err: the history could not be read
/// (a non-zero exit, or an answer that is not a JSON array) — "cannot tell", never "no".
fn hold_event_exists(m: &mut dyn Machine, id: &str, seq: &str) -> Result<bool, String> {
    let (rc, out) = m.call(&[
        "history".into(),
        id.into(),
        "--machine".into(),
        "bead".into(),
    ]);
    if rc != 0 {
        return Err(format!("history exited {rc}"));
    }
    let v: Value =
        serde_json::from_str(out.trim()).map_err(|e| format!("history: not JSON: {e}"))?;
    let rows = v.as_array().ok_or("history: not a JSON array")?;
    Ok(rows
        .iter()
        .any(|r| s(r, "seq") == seq && s(r, "event") == "Hold"))
}

/// `--json` out of a verb's argv: whether it was given, and the rest in order.
fn json_flag(args: &[String]) -> (bool, Vec<String>) {
    let json = args.iter().any(|a| a == "--json");
    (
        json,
        args.iter().filter(|a| *a != "--json").cloned().collect(),
    )
}

/// A verb that could not read the row it answers about: exit 1 for no row, exit 2 otherwise,
/// with the reason on stderr — nothing on stdout a caller could take for an answer.
fn cannot_read(rc: i32, verb: &str, id: &str) -> Answer {
    if rc == NO_ROW {
        return Answer {
            code: NO_ROW,
            stderr: format!("lc: {verb}: {id} has no lifecycle row\n"),
            ..Default::default()
        };
    }
    Answer { code: CANNOT_TELL, stderr: format!("cannot tell: lc: {verb}: {id}'s row could not be read (exit {rc}) — nothing answered\n"), ..Default::default() }
}

pub(crate) fn usage(what: &str) -> Answer {
    Answer {
        code: CANNOT_TELL,
        stderr: format!("usage: spira-lc {what}\n"),
        ..Default::default()
    }
}

fn actor_or(v: Option<&String>, default: &str) -> String {
    match v {
        Some(s) if !s.is_empty() => s.clone(),
        _ => default.to_string(),
    }
}

fn unknown_kind(kind: &str) -> Answer {
    Answer {
        code: CANNOT_TELL,
        stderr: format!("lc: unknown hold kind '{kind}'\n"),
        ..Default::default()
    }
}

/// A string field of a `dolt -r json` row: strings as they are, numbers as their text,
/// null or absent as empty.
pub(crate) fn s(row: &Value, k: &str) -> String {
    match row.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Null) | None => String::new(),
        Some(x) => x.to_string(),
    }
}

pub(crate) fn bead_field(v: &Value, k: &str) -> String {
    v.get("bead").map(|b| s(b, k)).unwrap_or_default()
}

/// `holds` is a JSON column, which `dolt -r json` hands back as JSON TEXT (rows.rs's own
/// `json_col` double-parses it too); a directly-nested array is accepted as well.
fn holds_of(v: Option<&Value>) -> Vec<String> {
    let parsed = match v {
        Some(Value::String(t)) if !t.is_empty() => serde_json::from_str(t).unwrap_or(Value::Null),
        Some(x) => x.clone(),
        None => Value::Null,
    };
    parsed
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// `spira-lc show <id>` parsed. Err(rc): 1 no row, 2 cannot tell — a non-zero exit other than
/// 1, or an exit-0 answer whose bead does not type-check (lc_state::bead_from: unknown state or
/// hold, a holds column that is not an array): a row read wrong is never a row read.
pub(crate) fn show(m: &mut dyn Machine, id: &str) -> Result<Value, i32> {
    show_typed(m, id).map(|(v, _)| v).map_err(|(rc, _)| rc)
}

/// [`show`] keeping the machine's own answer for the refusal text.
pub(crate) fn show_cause(m: &mut dyn Machine, id: &str) -> Result<Value, (i32, String)> {
    show_typed(m, id).map(|(v, _)| v)
}

/// [`show`] with the row typed.
fn typed_show(m: &mut dyn Machine, id: &str) -> Result<lc_state::Bead, i32> {
    show_typed(m, id).map(|(_, b)| b).map_err(|(rc, _)| rc)
}

fn show_typed(m: &mut dyn Machine, id: &str) -> Result<(Value, lc_state::Bead), (i32, String)> {
    let (rc, out) = m.call(&["show".into(), id.into()]);
    match lc_state::bead_from(rc, &out, out.trim()) {
        lc_state::Lookup::Found(b) => serde_json::from_str(out.trim())
            .map(|v| (v, b))
            .map_err(|e| (CANNOT_TELL, format!("spira-lc show: not JSON: {e}"))),
        lc_state::Lookup::NoRow => Err((NO_ROW, String::new())),
        lc_state::Lookup::CannotTell(why) => Err((CANNOT_TELL, why)),
    }
}

/// A bulk list: a machine that did not answer, or answered something that is not a JSON array
/// of rows, is exit 2 — never an empty list (sp-cxfgj5).
fn list(m: &mut dyn Machine, args: &[String], line: impl Fn(&Value) -> String) -> Answer {
    let (rc, out) = m.call(args);
    if rc != 0 {
        return Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "cannot tell: lc: {} exited {rc} — nothing listed\n",
                args.join(" ")
            ),
            ..Default::default()
        };
    }
    match serde_json::from_str::<Value>(out.trim()) {
        Ok(Value::Array(rows)) if lc_state::beads_of(&out).is_ok() => {
            Answer::out(0, rows.iter().map(&line).collect::<Vec<_>>().join("\n"))
        }
        _ => Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "cannot tell: lc: {} answered something that is not a list — nothing listed\n",
                args.join(" ")
            ),
            ..Default::default()
        },
    }
}

/// Apply one bead event under the CAS of the row as read. The event may depend on the row
/// (certify's tip invariant); `build` returning Err is a caller error, answered as given.
const ACTOR_MAX: usize = 128;

fn with_row(
    m: &mut dyn Machine,
    id: &str,
    actor: &str,
    build: impl FnOnce(&Value) -> Result<BeadEventKind, Answer>,
) -> Answer {
    if actor.chars().count() > ACTOR_MAX || actor.chars().any(char::is_whitespace) {
        return Answer {
            code: REFUSED,
            stderr: format!("lc: the actor must be one word of at most {ACTOR_MAX} characters, not free text (the verb carries no message text) — nothing sent\n"),
            ..Default::default()
        };
    }
    let v = match show(m, id) {
        Ok(v) => v,
        Err(rc) => return Answer::code(rc),
    };
    let (state, version) = (bead_field(&v, "state"), bead_field(&v, "version"));
    if state.is_empty() || version.is_empty() {
        return Answer::code(NO_ROW);
    }
    let kind = match build(&v) {
        Ok(k) => k,
        Err(a) => return a,
    };
    if let Some(why) = not_admitted(
        &kind,
        &state,
        &holds_of(v.get("bead").and_then(|b| b.get("holds"))),
    ) {
        return Answer {
            code: REFUSED,
            stderr: format!("lc: {id} is {state}; {why} — nothing sent\n"),
            ..Default::default()
        };
    }
    let (code, text) = event(
        m,
        "bead",
        id,
        &state,
        &version,
        actor,
        &serde_json::to_string(&kind).unwrap_or_default(),
    );
    Answer {
        code,
        stderr: if code == 0 { String::new() } else { text },
        ..Default::default()
    }
}

/// Why the state just read cannot take `kind`, for the events whose writers act on a read
/// that may predate a move; None when the machine admits it (or the writer is not one of those).
fn not_admitted(kind: &BeadEventKind, state: &str, holds: &[String]) -> Option<&'static str> {
    match kind {
        BeadEventKind::Reply { .. } | BeadEventKind::AskWithdrawn
            if !holds.iter().any(|h| h == "ask") =>
        {
            Some("it holds no ask")
        }
        BeadEventKind::HolderDead if state != "WORKING" && state != "SUBMITTED" => {
            Some("it has no holder to reap")
        }
        BeadEventKind::Phase { .. }
            if BeadState::from_str(state).is_some_and(BeadState::is_terminal) =>
        {
            Some("it is already closed")
        }
        _ => None,
    }
}

fn event(
    m: &mut dyn Machine,
    machine: &str,
    id: &str,
    expect: &str,
    version: &str,
    actor: &str,
    kind: &str,
) -> (i32, String) {
    m.call(&[
        "event".into(),
        machine.into(),
        id.into(),
        "--expect".into(),
        expect.into(),
        "--version".into(),
        version.into(),
        "--actor".into(),
        actor.into(),
        "--kind".into(),
        kind.into(),
    ])
}

/// HoldCause is a closed enum — the category a hold kind already implies; the caller's own
/// prose reaches the row as the event's `detail`.
fn hold_cause(k: HoldKind) -> HoldCause {
    match k {
        HoldKind::Poison => HoldCause::AttemptsExhausted,
        HoldKind::Ask => HoldCause::OperatorQuestion,
        HoldKind::Wait => HoldCause::UnlandedBlocker,
        HoldKind::Manual => HoldCause::ManualHold,
        HoldKind::IssueMatch => HoldCause::Verification,
        HoldKind::ResultOwed => HoldCause::ResultOwed,
    }
}

/// A timed snooze is a backoff, not a blocker: only a wait the caller gave no snooze is
/// `unlanded-blocker`. `None`: the purpose does not fit the kind — a manual hold names one of
/// the two, and no other kind takes one.
fn hold_cause_for(k: HoldKind, reason: &str, purpose: Option<&str>) -> Option<HoldCause> {
    match (k, purpose) {
        (HoldKind::Manual, Some("sequence")) => Some(HoldCause::Sequencing),
        (HoldKind::Manual, Some("verify")) => Some(HoldCause::Verification),
        (HoldKind::Manual, _) | (_, Some(_)) => None,
        (HoldKind::Wait, None) if reason.starts_with(lc_state::SNOOZE_PREFIX) => {
            Some(HoldCause::NoProgressBackoff)
        }
        (_, None) => Some(hold_cause(k)),
    }
}

const PURPOSE_REFUSAL: &str = "lc: a manual hold needs --purpose sequence (it waits for other work) or --purpose verify (it vouches for the tip); no hold was applied\n";

fn hold(
    m: &mut dyn Machine,
    id: &str,
    kind: &str,
    cause: &str,
    purpose: Option<&str>,
    actor: &str,
) -> Answer {
    with_row(m, id, actor, |_| {
        match HoldKind::from_str(kind) {
        Some(HoldKind::Wait) if lc_state::names_directive(cause) && lc_state::snooze_until(cause).is_none() => Err(Answer {
            code: REFUSED,
            stderr: format!("lc: wait hold reason {cause:?} is not understood; a timed snooze is \"snooze-until:<epoch seconds>[ explanation]\"; no hold was applied\n"),
            ..Default::default()
        }),
        Some(k) => match hold_cause_for(k, cause, purpose) {
            Some(why) => Ok(BeadEventKind::Hold { kind: k, cause: why, detail: Some(cause.to_string()) }),
            None => Err(Answer { code: REFUSED, stderr: PURPOSE_REFUSAL.into(), ..Default::default() }),
        },
        None => Err(unknown_kind(kind)),
    }
    })
}

// ---- delivery exits (lc-delivery.sh) -------------------------------------------------

/// lib.sh `log`: the line format every harness log reader already parses.
pub fn log_line(msg: &str) -> String {
    format!("{} spira: {msg}\n", utc_now())
}

fn utc_now() -> String {
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    fmt_utc(t)
}

/// `date -u +%Y-%m-%dT%H:%M:%SZ` for an epoch second.
pub fn fmt_utc(t: i64) -> String {
    let (days, secs) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{mo:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn deliver(args: &[String], m: &mut dyn Machine) -> Answer {
    use spira_store::lifecycle_row::{plan_delivery, Delivery, NotRecorded, Step};
    let sub = args.first().map(String::as_str).unwrap_or("");
    let a = |i: usize| args.get(i).cloned().unwrap_or_default();
    let (id, repo, branch, delivery) = match sub {
        // The proof is a merge-tree comparison against the merge commit, never the branch's
        // own ancestry: a squash merge rewrites every SHA the branch carried.
        "pr-merged" if args.len() >= 5 => {
            let in_force = Delivery::PrMerged { merge_sha: a(4), in_force: None };
            (a(2), a(1), a(3), in_force)
        }
        "push-delivered" if args.len() >= 3 => (a(1), String::new(), String::new(), Delivery::PushDelivered { sha: a(2) }),
        _ => {
            return usage("deliver pr-merged <repo> <bead-id> <branch> <merge-sha> | push-delivered <bead-id> <sha>")
        }
    };
    let actor = delivery.actor();
    // One read decides: no bead row is no delivery row, but a read that could not tell is
    // "cannot tell" — never "no row, inert" (sp-cxfgj5).
    let shown = match show(m, &id) {
        Ok(v) => v,
        Err(NO_ROW) => serde_json::json!({}),
        Err(rc) => return cannot_read(rc, "deliver", &id),
    };
    // The git proof is read only for a row with no delivery round: a row in one is skipped.
    let delivery = match delivery {
        Delivery::PrMerged { merge_sha, .. } => {
            let repo = std::path::Path::new(&repo);
            let live = !matches!(
                bead_field(&shown, "state").as_str(),
                "" | "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE"
            );
            let in_force = if !live || shown.get("delivery").is_some_and(Value::is_object) {
                None
            } else if crate::git_evidence::change_in_force(repo, &branch, &merge_sha) {
                Some(format!("merge-tree:{merge_sha}"))
            } else if !crate::git_evidence::ref_resolves(repo, &branch)
                && crate::git_evidence::is_ancestor(repo, &merge_sha, "HEAD")
            {
                Some(format!("ancestry:{merge_sha}"))
            } else {
                None
            };
            Delivery::PrMerged {
                merge_sha,
                in_force,
            }
        }
        d => d,
    };
    match plan_delivery(&delivery, &shown) {
        Step::Bead { kind, .. } => {
            let proof = match &*kind {
                BeadEventKind::ContentOnBase { proof } => proof.clone(),
                _ => String::new(),
            };
            let ans = with_row(m, &id, actor, |_| Ok((*kind).clone()));
            let how = if sub == "pr-merged" { "merged pull request" } else { "push" };
            let line = if ans.code == 0 {
                let to = if sub == "pr-merged" { "LANDED" } else { "CERTIFIED -> LANDED" };
                format!("lc: {id} landed by {how} — {to} (no delivery round; {actor}, {proof})")
            } else {
                format!("lc: {id} landed by {how}, but the LANDED event was refused or unreachable ({actor}, exit {})", ans.code)
            };
            Answer::out(ans.code, log_line(&line))
        }
        Step::Skip(NotRecorded::InDeliveryRound { state }) => Answer::out(NO_ROW, log_line(&format!("lc: {id} is in a delivery round ({state}) — not recording {actor}'s event"))),
        Step::Skip(why @ NotRecorded::AwaitingReply) => Answer::out(NO_ROW, log_line(&format!("lc: {id}: {why} — not recording {actor}'s event"))),
        Step::Skip(_) => Answer::out(NO_ROW, log_line(&format!("lc: no delivery row for {id} — not recording {actor}'s event (inert until the delivery round lands)"))),
    }
}

// ---- certification onto events (lifecycle-cert.sh) -----------------------------------

/// gate.sh's verdict reasons onto GateRedReason's closed set, once, so a reason spira-lc
/// cannot parse never turns an applicable event into a silent "cannot tell".
pub fn gate_red_reason(raw: &str) -> GateRedReason {
    match raw {
        "syntax" => GateRedReason::Syntax,
        "beads-data" | "foreign-harness" => GateRedReason::PolicyViolation,
        "no-rebase" => GateRedReason::NoRebase,
        "timeout" => GateRedReason::Timeout,
        "confine" => GateRedReason::Confine,
        "phantom-bead-id" => GateRedReason::PhantomBeadId,
        "image-build" => GateRedReason::ImageBuild,
        _ => GateRedReason::SuitesFailed,
    }
}

fn state_version(m: &mut dyn Machine, id: &str) -> Option<(String, String, Value)> {
    state_version_cause(m, id).ok()
}

/// [`state_version`] telling a row that is absent from one that could not be read.
fn state_version_cause(
    m: &mut dyn Machine,
    id: &str,
) -> Result<(String, String, Value), CertifyAnswer> {
    let v = match show_cause(m, id) {
        Ok(v) => v,
        Err((NO_ROW, _)) => {
            return Err(CertifyAnswer::new(CertifyResult::Refused)
                .because(CertifyCause::NoRow, "no lifecycle row yet"))
        }
        Err((_, why)) => {
            let why = if why.trim().is_empty() {
                "the row could not be read"
            } else {
                &why
            };
            return Err(CertifyAnswer::new(CertifyResult::Unavailable)
                .because(CertifyCause::RowUnreadable, why));
        }
    };
    let (st, ver) = (bead_field(&v, "state"), bead_field(&v, "version"));
    if st.is_empty() || ver.is_empty() {
        return Err(CertifyAnswer::new(CertifyResult::Unavailable).because(
            CertifyCause::RowUnreadable,
            "the row has no state or version",
        ));
    }
    Ok((st, ver, v))
}

/// A certify answer: the typed answer on stdout, the exit code its result implies.
fn typed(verb: &str, detail: String, a: CertifyAnswer) -> Answer {
    let code = match a.result {
        CertifyResult::Applied | CertifyResult::Already => 0,
        CertifyResult::Refused
            if matches!(
                a.cause,
                Some(CertifyCause::NoRow | CertifyCause::UnknownOutcome)
            ) =>
        {
            CANNOT_TELL
        }
        CertifyResult::Refused => REFUSED,
        CertifyResult::Unavailable => CANNOT_TELL,
    };
    let mut ans = Answer::cert(code, verb, detail);
    ans.stdout = a.to_line();
    ans
}

fn submit_kind(tip: &str) -> String {
    serde_json::to_string(&BeadEventKind::Submit {
        tip: tip.to_string(),
    })
    .unwrap_or_default()
}

/// Only `queue submit` (which gated the branch tip itself) may move a SUBMITTED row's tip or walk an
/// unheld READY or REWORK row; a keyed worker pass at another tip stays a refused stale verdict.
const BRANCH_TIP_DETAIL: &str = "queue-submit";

/// The gate's own verdict is for the commit it started on, which the row may have replaced since;
/// the landing pass offers its verdict on the branch tip, so it may still move a CERTIFIED row.
const GATE_ACTOR: &str = "gate";

fn claim_unheld(
    m: &mut dyn Machine,
    id: &str,
    st: &str,
    ver: &str,
    row: &Value,
    actor: &str,
) -> Option<(String, String)> {
    if !holds_of(row.get("bead").and_then(|b| b.get("holds"))).is_empty() {
        return Some((st.to_string(), ver.to_string()));
    }
    let claim = BeadEventKind::Claim {
        holder: actor.to_string(),
        lease_until: 0,
        stack: Default::default(),
        stack_depth: 0,
        stack_max_depth: 0,
        persona: None,
        directed: None,
        account: None,
        launch: None,
    };
    let _ = event(
        m,
        "bead",
        id,
        st,
        ver,
        actor,
        &serde_json::to_string(&claim).unwrap_or_default(),
    );
    state_version(m, id).map(|(s, v, _)| (s, v))
}

/// Move the row as close to SUBMITTED-at-<tip> as an event can. A WORKING row is a live claim
/// and a REWORK row has no Submit, so a keyed verdict for either is for a bead that moved on:
/// skipped, not refused; only `queue-submit` walks one, claiming an unheld row first (a REWORK
/// one never back to its ejected red tip, which would strand the claim). A CERTIFIED row at another
/// tip is voided by Submit (the tip invariant, as bead.rs's own Certified+Submit arm has it), except
/// under the gate's keyed verdict: `Err` carries the tip the row holds. None: the row is unreadable.
fn reach_submitted(
    m: &mut dyn Machine,
    id: &str,
    tip: &str,
    outcome: &str,
    detail: &str,
    actor: &str,
) -> Result<Result<(String, String), String>, CertifyAnswer> {
    let unread = || {
        CertifyAnswer::new(CertifyResult::Unavailable)
            .because(CertifyCause::RowUnreadable, "the row could not be read")
    };
    let (mut st, mut ver, row) = state_version_cause(m, id)?;
    let held = bead_field(&row, "tip");
    if st == "CERTIFIED" && held != tip && actor == GATE_ACTOR && detail != BRANCH_TIP_DETAIL {
        return Ok(Err(held));
    }
    let branch_tip = matches!(outcome, "pass" | "submit") && detail == BRANCH_TIP_DETAIL;
    let reworked = st == "REWORK" && bead_field(&row, "ejected_red_tip") != tip;
    if (st == "READY" || reworked) && branch_tip {
        (st, ver) = claim_unheld(m, id, &st, &ver, &row, actor).ok_or_else(unread)?;
    }
    let resubmit = match st.as_str() {
        "WORKING" => branch_tip,
        "CERTIFIED" => held != tip,
        "SUBMITTED" => branch_tip && held != tip,
        _ => false,
    };
    if resubmit {
        let _ = event(m, "bead", id, &st, &ver, actor, &submit_kind(tip));
        (st, ver, _) = state_version_cause(m, id)?;
    }
    Ok(Ok((st, ver)))
}

/// Where a red gate failed: the fence or suite and its last output line, either possibly empty.
#[derive(Default)]
struct RedAt {
    step: String,
    message: String,
    deny: String,
    started: String,
}

impl RedAt {
    fn bounded(s: &str) -> Option<String> {
        let s = crate::facts::bounded(s);
        (!s.trim().is_empty()).then_some(s)
    }
}

/// The answer to a verdict's event: applied, or what the machine said of it. Only a refusal is a
/// refusal; any other failure is the store not answering.
fn written(
    id: &str,
    tip: &str,
    outcome: &str,
    wrote: (i32, String),
    applied_detail: String,
    held: impl FnOnce() -> String,
) -> Answer {
    let (code, text) = wrote;
    if code == 0 {
        return typed(
            "applied",
            applied_detail,
            CertifyAnswer::new(CertifyResult::Applied),
        );
    }
    if code == REFUSED {
        let held = held();
        let stale = !held.is_empty() && held != tip;
        let mut a = if stale {
            let mut a = typed(
                "refused",
                format!("{outcome} tip={tip}"),
                CertifyAnswer::new(CertifyResult::Refused)
                    .because(CertifyCause::Stale, &tip_mismatch(id, &held, tip))
                    .holding(&held),
            );
            a.stderr = tip_mismatch(id, &held, tip);
            a
        } else {
            typed(
                "refused",
                format!("{outcome} tip={tip}"),
                CertifyAnswer::new(CertifyResult::Refused).because(
                    if text.starts_with(crate::control::state::RED_WITHDRAWN) {
                        CertifyCause::Withdrawn
                    } else {
                        CertifyCause::Rejected
                    },
                    &text,
                ),
            )
        };
        if !stale {
            a.stderr = format!("spira-lc certify: {id} refused: {}\n", text.trim());
        }
        return a;
    }
    typed(
        "cannot-tell",
        format!("{outcome} tip={tip} — the write was not answered"),
        CertifyAnswer::new(CertifyResult::Unavailable).because(CertifyCause::WriteFailed, &text),
    )
}

/// The verdict of a re-judge of a REWORK row's red tip: the machine alone decides whether the
/// row still waits for one, so a row claimed meanwhile records nothing.
fn rejudge(
    m: &mut dyn Machine,
    id: &str,
    tip: &str,
    outcome: &str,
    detail: &str,
    actor: &str,
    red_at: &RedAt,
) -> Answer {
    let (state, version, _) = match state_version_cause(m, id) {
        Ok(at) => at,
        Err(a) => return unread(a),
    };
    let kind = match outcome {
        "rejudged" => BeadEventKind::Rejudged { tip: tip.into() },
        _ => BeadEventKind::RejudgeRed {
            tip: tip.into(),
            reason: gate_red_reason(detail),
            step: RedAt::bounded(&red_at.step),
            message: RedAt::bounded(&red_at.message),
            deny: RedAt::bounded(&red_at.deny),
        },
    };
    let wrote = event(
        m,
        "bead",
        id,
        &state,
        &version,
        actor,
        &serde_json::to_string(&kind).unwrap_or_default(),
    );
    let refusal = format!("{id} is {state}; {outcome} of {tip} refused — nothing recorded");
    let mut a = written(
        id,
        tip,
        outcome,
        wrote.clone(),
        format!("{outcome} tip={tip}"),
        String::new,
    );
    if wrote.0 == REFUSED {
        a.stderr = format!("spira-lc certify: {refusal}\n");
    }
    a
}

/// A row that could not be had, as the answer: nothing was recorded.
fn unread(a: CertifyAnswer) -> Answer {
    let detail = a.evidence.clone().unwrap_or_default();
    typed("cannot-tell", detail, a)
}

fn certify(
    m: &mut dyn Machine,
    id: &str,
    tip: &str,
    outcome: &str,
    detail: &str,
    actor: &str,
    red_at: &RedAt,
) -> Answer {
    if matches!(outcome, "rejudged" | "rejudge-red") {
        return rejudge(m, id, tip, outcome, detail, actor, red_at);
    }
    let (state, version) = match reach_submitted(m, id, tip, outcome, detail, actor) {
        Ok(Ok(at)) => at,
        Ok(Err(held)) => {
            let line = tip_mismatch(id, &held, tip);
            let mut a = typed(
                "skip",
                format!("{outcome} tip={tip} — stale, row is at {held}"),
                CertifyAnswer::new(CertifyResult::Refused)
                    .because(CertifyCause::Stale, &line)
                    .holding(&held),
            );
            a.stderr = line;
            return a;
        }
        Err(a) => return unread(a),
    };
    // A pass on a row already CERTIFIED at this tip (reach_submitted resubmits or refuses any
    // other tip) is the same verdict again: idempotent success, no event. Answering "skip" made a
    // fail-closed caller treat a certified bead as uncertified (sp-e9o2y's CHECK6).
    if state == "CERTIFIED" && matches!(outcome, "pass" | "submit") {
        return typed(
            "already",
            format!("{outcome} tip={tip} — already CERTIFIED"),
            CertifyAnswer::new(CertifyResult::Already),
        );
    }
    if outcome == "submit" {
        return if state == "SUBMITTED" {
            typed(
                "submitted",
                format!("submitted tip={tip}"),
                CertifyAnswer::new(CertifyResult::Applied),
            )
        } else {
            let why = format!("state={state} tip={tip} outcome=submit — not SUBMITTED");
            typed(
                "skip",
                why.clone(),
                CertifyAnswer::new(CertifyResult::Refused)
                    .because(CertifyCause::NotSubmitted, &why),
            )
        };
    }
    let in_round = state == "IN_DELIVERY" && outcome == "red";
    if state != "SUBMITTED" && !in_round {
        let why = format!("state={state} tip={tip} outcome={outcome} — not SUBMITTED");
        let mut a = typed(
            "skip",
            why.clone(),
            CertifyAnswer::new(CertifyResult::Refused).because(CertifyCause::NotSubmitted, &why),
        );
        a.stderr = format!(
            "spira-lc certify: {id} is {state}, not SUBMITTED; gated {tip} — nothing recorded\n"
        );
        return a;
    }
    if matches!(outcome, "infra" | "nothing") && state == "SUBMITTED" {
        // The stale-tip check is a read: one that could not tell refuses to apply, never skips
        // the check (sp-cxfgj5).
        let Some((_, _, row)) = state_version(m, id) else {
            let why = format!("{outcome} tip={tip} — the row's tip could not be read");
            return typed(
                "cannot-tell",
                why.clone(),
                CertifyAnswer::new(CertifyResult::Unavailable)
                    .because(CertifyCause::TipUnreadable, &why),
            );
        };
        let row_tip = bead_field(&row, "tip");
        if row_tip != tip {
            let why = format!("{outcome} tip={tip} — stale, row is at {row_tip}");
            return typed(
                "skip",
                why.clone(),
                CertifyAnswer::new(CertifyResult::Refused)
                    .because(CertifyCause::Stale, &why)
                    .holding(&row_tip),
            );
        }
        let reason = bead_field(&row, "reason");
        if outcome == "nothing"
            && lifecycle::bead::certifies_nothing(BeadState::Submitted, Some(&reason))
        {
            return typed(
                "already",
                format!("nothing tip={tip} — already recorded"),
                CertifyAnswer::new(CertifyResult::Already),
            );
        }
    }
    let kind = match outcome {
        "pass" => BeadEventKind::GatePass {
            tip: tip.into(),
            gate_key: detail.into(),
        },
        "red" => BeadEventKind::GateRed {
            tip: tip.into(),
            reason: gate_red_reason(detail),
            step: RedAt::bounded(&red_at.step),
            message: RedAt::bounded(&red_at.message),
            deny: RedAt::bounded(&red_at.deny),
            run_started: Some(red_at.started.parse().unwrap_or(0)),
        },
        "infra" => BeadEventKind::GateInfra { tip: tip.into() },
        "nothing" => BeadEventKind::GateNothing { tip: tip.into() },
        other => {
            let why = format!("unknown outcome {other}");
            return typed(
                "cannot-tell",
                why.clone(),
                CertifyAnswer::new(CertifyResult::Refused)
                    .because(CertifyCause::UnknownOutcome, &why),
            );
        }
    };
    let wrote = event(
        m,
        "bead",
        id,
        &state,
        &version,
        actor,
        &serde_json::to_string(&kind).unwrap_or_default(),
    );
    let marked = if in_round {
        " (in delivery — marked for eject)"
    } else {
        ""
    };
    written(
        id,
        tip,
        outcome,
        wrote,
        format!("{outcome} tip={tip}{marked}"),
        || {
            state_version(m, id)
                .map(|(_, _, row)| bead_field(&row, "tip"))
                .unwrap_or_default()
        },
    )
}

/// The human's line for a stale verdict; nothing decides on its words.
fn tip_mismatch(id: &str, held: &str, tip: &str) -> String {
    format!("spira-lc certify: {id} refused: tip mismatch: held {held}, gated {tip}\n")
}

/// Move a SUBMITTED row to the branch tip the gate judged: a gate verdict for a tip the row
/// does not hold is otherwise refused forever.
fn resubmit_submitted(m: &mut dyn Machine, id: &str, tip: &str, actor: &str) -> Answer {
    let Some((state, version, row)) = state_version(m, id) else {
        return Answer::cert(CANNOT_TELL, "cannot-tell", "no lifecycle row yet".into());
    };
    if state != "SUBMITTED" {
        return Answer::cert(
            REFUSED,
            "skip",
            format!("resubmit-submitted: state={state} is not SUBMITTED"),
        );
    }
    if bead_field(&row, "tip") == tip {
        return Answer::cert(
            APPLIED,
            "already",
            format!("resubmit-submitted tip={tip} — row already holds it"),
        );
    }
    let (rc, out) = event(m, "bead", id, &state, &version, actor, &submit_kind(tip));
    if rc == 0 {
        return Answer::cert(APPLIED, "applied", format!("resubmit-submitted tip={tip}"));
    }
    let mut a = Answer::cert(REFUSED, "refused", format!("resubmit-submitted tip={tip}"));
    a.stderr = format!(
        "spira-lc resubmit-submitted: {id} refused ({}) — nothing changed\n",
        out.trim()
    );
    a
}

/// Record a moved tip with NO verdict — the tip invariant voiding a stale certification.
fn resubmit(m: &mut dyn Machine, id: &str, tip: &str, actor: &str) -> Answer {
    let v = match show(m, id) {
        Ok(v) => v,
        Err(_) => return Answer::cert(CANNOT_TELL, "cannot-tell", "spira-lc show failed".into()),
    };
    let (state, version) = (bead_field(&v, "state"), bead_field(&v, "version"));
    if state.is_empty() || version.is_empty() {
        return Answer::cert(CANNOT_TELL, "cannot-tell", "no lifecycle row yet".into());
    }
    if !matches!(state.as_str(), "WORKING" | "REWORK" | "CERTIFIED") {
        let mut a = Answer::cert(
            REFUSED,
            "skip",
            format!("resubmit: state={state} not eligible for tip={tip}"),
        );
        a.stderr = format!("spira-lc resubmit: {id} is {state}; resubmit moves the tip of a WORKING or CERTIFIED bead — nothing changed\n");
        return a;
    }
    let (rc, out) = event(m, "bead", id, &state, &version, actor, &submit_kind(tip));
    if rc == 0 {
        return Answer::cert(APPLIED, "applied", format!("resubmit tip={tip}"));
    }
    let mut a = Answer::cert(REFUSED, "refused", format!("resubmit tip={tip}"));
    a.stderr = format!(
        "spira-lc resubmit: {id} is {state} and the machine has no Submit from it ({}); claim the bead, then send Submit with `spira-lc event` — nothing changed\n",
        out.trim()
    );
    a
}

/// Move a REWORK bead held by hand, a READY bead nobody has claimed, or a SUBMITTED one to a new tip, leaving it SUBMITTED,
/// with no gate verdict: the round it is admitted to certifies it. The machine refuses a REWORK
/// row with no manual hold.
fn retip(m: &mut dyn Machine, id: &str, tip: &str, actor: &str, glass: BreakGlass) -> Answer {
    let Some((state, version, _)) = state_version(m, id) else {
        return Answer::cert(CANNOT_TELL, "cannot-tell", "no lifecycle row yet".into());
    };
    if !matches!(state.as_str(), "REWORK" | "READY" | "SUBMITTED") {
        let mut a = Answer::cert(
            REFUSED,
            "skip",
            format!("retip: state={state} not eligible for tip={tip}"),
        );
        a.stderr = format!(
            "spira-lc retip: {id} is {state}, not REWORK, READY or SUBMITTED — nothing changed\n"
        );
        return a;
    }
    if let Some(missing) = glass.gap(actor, tip) {
        let mut a = Answer::cert(REFUSED, "refused", format!("retip tip={tip}"));
        a.stderr = format!(
            "spira-lc retip: {id} refused: break-glass needs {missing} — nothing changed\n"
        );
        return a;
    }
    let kind = serde_json::to_string(&BeadEventKind::Resubmit {
        tip: tip.to_string(),
        break_glass: glass,
    })
    .unwrap_or_default();
    let (rc, out) = event(m, "bead", id, &state, &version, actor, &kind);
    if rc == 0 {
        return Answer::cert(APPLIED, "applied", format!("retip tip={tip}"));
    }
    let mut a = Answer::cert(REFUSED, "refused", format!("retip tip={tip}"));
    a.stderr = format!(
        "spira-lc retip: {id} refused: {} — nothing changed\n",
        out.trim()
    );
    a
}

/// Withdraw a red recorded against `tip` that was not the tree's fault. The machine refuses a row
/// whose recorded red is not `tip`, and a move without its provenance.
fn absolve(m: &mut dyn Machine, id: &str, tip: &str, actor: &str, glass: BreakGlass) -> Answer {
    let Some((state, version, _)) = state_version(m, id) else {
        return Answer::cert(CANNOT_TELL, "cannot-tell", "no lifecycle row yet".into());
    };
    let kind = serde_json::to_string(&BeadEventKind::Absolve {
        tip: tip.to_string(),
        break_glass: glass,
    })
    .unwrap_or_default();
    let (rc, out) = event(m, "bead", id, &state, &version, actor, &kind);
    if rc == 0 {
        return Answer::cert(APPLIED, "applied", format!("absolve tip={tip}"));
    }
    let mut a = Answer::cert(REFUSED, "refused", format!("absolve tip={tip}"));
    a.stderr = format!(
        "spira-lc absolve: {id} refused: {} — nothing changed\n",
        out.trim()
    );
    a
}

/// `renew <id> <holder> <lease-until>` — a working dwarf extends its own lease (sp-2jf0a). The
/// Claim sets `lease_until` once; without this the stale-lease reaper clears every session
/// that outlives lease + reclaim_grace. Like `unclaim`, it acts only on a row WORKING under
/// `holder`, and sends the event AS the holder, so the machine's own holder check (a
/// `NotHolder` refusal) backs this read: a reaped dwarf's late renewal can never extend the
/// lease of the dwarf the bead was handed to. A holder that stops renewing still expires.
///
/// Exit: 0 renewed · 1 not this holder's WORKING row (held by another, past WORKING, no row)
/// · 2 cannot tell, or usage · 3 refused (a race, or a deadline that does not advance).
fn renew(m: &mut dyn Machine, args: &[String]) -> Answer {
    let (Some(id), Some(holder), Some(until)) = (
        args.first().filter(|s| !s.is_empty()),
        args.get(1).filter(|s| !s.is_empty()),
        args.get(2).and_then(|s| s.parse::<i64>().ok()),
    ) else {
        return usage("renew <bead-id> <holder> <lease-until-epoch>");
    };
    let not_held = |why: String| Answer {
        code: NO_ROW,
        stderr: format!("spira-lc renew: {id}: {why}\n"),
        ..Default::default()
    };
    let v = match show(m, id) {
        Ok(v) => v,
        Err(NO_ROW) => return not_held("no lifecycle row".into()),
        Err(rc) => return Answer::code(rc),
    };
    let (state, version, cur) = (
        bead_field(&v, "state"),
        bead_field(&v, "version"),
        bead_field(&v, "holder"),
    );
    if state != "WORKING" {
        return not_held(format!("{state}, not WORKING — no lease to renew"));
    }
    if cur != *holder {
        return not_held(format!("held by {cur:?}, not {holder}"));
    }
    let kind =
        serde_json::to_string(&BeadEventKind::Renew { lease_until: until }).unwrap_or_default();
    match event(m, "bead", id, &state, &version, holder, &kind) {
        (APPLIED, _) => Answer::code(APPLIED),
        (rc, out) => Answer {
            code: rc,
            stderr: format!("spira-lc renew: {id}: {}\n", out.trim()),
            ..Default::default()
        },
    }
}

/// `phase <bead-id> <holder> <claimed|building|session|teardown>` — the
/// holder's move to its next phase. Exit: 0 applied · 1 no row · 2 cannot tell · 3 refused
/// (not WORKING, not the holder, or not strictly forward — the refusal names the state).
fn phase(m: &mut dyn Machine, args: &[String]) -> Answer {
    let (Some(id), Some(holder), Some(name)) = (args.first(), args.get(1), args.get(2)) else {
        return usage("phase <bead-id> <holder> <claimed|building|session|teardown>");
    };
    let Some(phase) = DwarfPhase::from_str(name) else {
        return usage(&format!(
            "phase: unknown phase {name:?}; one of {}",
            DwarfPhase::ALL.map(DwarfPhase::as_str).join(" ")
        ));
    };
    with_row(m, id, holder, |_| Ok(BeadEventKind::Phase { phase }))
}

/// `disposition <bead-id> <lapsed|thrash|signin|unbuilt|slain> [note] [actor]` — record how the session was
/// cut short on the WORKING row; the teardown reads it instead of a marker file.
fn disposition(m: &mut dyn Machine, args: &[String]) -> Answer {
    let (Some(id), Some(name)) = (args.first(), args.get(1)) else {
        return usage("disposition <bead-id> <lapsed|thrash|signin|unbuilt|slain> [note] [actor]");
    };
    let Some(status) = DispositionStatus::from_str(name) else {
        return usage(&format!(
            "disposition: unknown status {name:?}; one of {}",
            DispositionStatus::ALL
                .map(DispositionStatus::as_str)
                .join(" ")
        ));
    };
    let note = args.get(2).cloned().unwrap_or_default();
    with_row(m, id, &actor_or(args.get(3), "dwarf"), |_| {
        Ok(BeadEventKind::Disposition {
            status,
            note: note.clone(),
        })
    })
}

/// The ReturnedReason a reopen's free-text cause earns: an eject is the batch's own, anything
/// else a CERTIFIED or in-delivery bead is handed back for is the base having moved.
fn reopen_returned_reason(cause: &str) -> ReturnedReason {
    match cause {
        "eject" | "batch-eject" => ReturnedReason::BatchEjected,
        "eject-red" => ReturnedReason::BatchEjectedRed,
        "batch-conflict" => ReturnedReason::BatchConflict,
        "base-withdrawn" => ReturnedReason::BaseWithdrawn,
        "pr-checks-red" => ReturnedReason::PrChangesRequested,
        _ => ReturnedReason::PushRejected,
    }
}

fn round_owned_cause(cause: &str) -> bool {
    reopen_returned_reason(cause) != ReturnedReason::PushRejected
}

/// Whether `cause` names a red found on the tree itself: a reopen's own names, or a gate
/// verdict token. `gate_red_reason`'s fallback is not a token, so it bars nothing here.
fn reopen_bars_tip(cause: &str) -> bool {
    let verdict = gate_red_reason(cause);
    matches!(
        cause,
        "eject-red"
            | "gate-red"
            | "suites-failed"
            | "confine-fail"
            | "confine-violation"
            | "cert-gate-red"
            | "pr-checks-red"
            | "fast-tier-red"
    ) || (verdict != GateRedReason::SuitesFailed
        && lifecycle::bead::mark_bars_tip(verdict.as_str()))
}

/// `reopen <id> [cause] [actor]` — hand a bead back to its builder: the machine's
/// return-to-rework, recording the event the row's own state implies. SUBMITTED Reopened ·
/// CERTIFIED Deliver then Returned · IN_DELIVERY Returned · WORKING Release · READY or REWORK
/// nothing (already there) · terminal refused. A hold stays on the row: reopening is not an
/// unhold.
///
/// Exit: 0 reopened, or already open · 1 no row · 2 cannot tell · 3 refused (terminal, or the
/// event lost its CAS).
fn reopen(m: &mut dyn Machine, id: &str, cause: &str, actor: &str, v: &Value) -> Answer {
    let refuse = |why: String| Answer {
        code: REFUSED,
        stderr: format!("spira-lc reopen: {id}: {why}\n"),
        ..Default::default()
    };
    let (state, version) = (bead_field(v, "state"), bead_field(v, "version"));
    if state.is_empty() || version.is_empty() {
        return Answer::code(NO_ROW);
    }
    let send = |m: &mut dyn Machine, expect: &str, version: &str, kind: BeadEventKind| {
        event(
            m,
            "bead",
            id,
            expect,
            version,
            actor,
            &serde_json::to_string(&kind).unwrap_or_default(),
        )
    };
    let returned = BeadEventKind::Returned {
        reason: reopen_returned_reason(cause),
    };
    let rc = match state.as_str() {
        "READY" | "REWORK" => return Answer::code(APPLIED),
        "WORKING" => send(m, &state, &version, BeadEventKind::Release).0,
        "SUBMITTED" => {
            let kind = BeadEventKind::Reopened {
                tip: bead_field(v, "tip"),
                cause: cause.to_string(),
                bars_tip: reopen_bars_tip(cause),
            };
            send(m, &state, &version, kind).0
        }
        "IN_DELIVERY" => {
            let batched = v
                .get("delivery")
                .is_some_and(|d| s(d, "state") == "BATCHED");
            if batched && !round_owned_cause(cause) {
                return refuse("a live round holds it (BATCHED); the round's verdict decides — only an eject returns it".into());
            }
            send(m, &state, &version, returned).0
        }
        "CERTIFIED" => match send(m, &state, &version, BeadEventKind::Deliver).0 {
            APPLIED => match version.parse::<u64>() {
                Ok(n) => send(m, "IN_DELIVERY", &(n + 1).to_string(), returned).0,
                Err(_) => CANNOT_TELL,
            },
            rc => rc,
        },
        other => {
            return refuse(format!(
                "{other} is terminal — a finished bead is not reopened"
            ))
        }
    };
    match rc {
        APPLIED => Answer::code(APPLIED),
        REFUSED => refuse("the row moved under the reopen (lost the compare-and-swap)".into()),
        rc => Answer::code(rc),
    }
}

/// The bd half a verb needs: an epic's own close. Behind a trait so the compositions below
/// are unit-testable without bd.
pub trait Bd {
    /// The bead's bd `issue_type` (`task`, `epic`, ...).
    fn issue_type(&mut self, id: &str) -> Result<String, String>;
    /// `bd close <id> --reason <reason>`.
    fn close(&mut self, id: &str, reason: &str) -> Result<(), String>;
    /// `(id, close_reason)` for each of `ids` whose bd status is closed.
    fn closed(&mut self, ids: &[String]) -> Result<Vec<(String, String)>, String>;
    /// The subset of `ids` that bd has a bead for, in any status.
    fn known(&mut self, ids: &[String]) -> Result<Vec<String>, String>;
    /// The subset of `ids` whose bd status is not closed.
    fn open_among(&mut self, ids: &[String]) -> Result<Vec<String>, String>;
    /// The store half of a reopen: bd status open, no assignee, no submitted label — so a bead
    /// the machine handed back reads open wherever bd is still read (sp-swh8b8). Idempotent.
    fn reopen(&mut self, id: &str) -> Result<(), String>;
    /// The work beads an ask names on its `work-bead:<id>` labels; empty for any other bead.
    fn work_beads(&mut self, id: &str) -> Result<Vec<String>, String>;
    /// Whether the bead came from outside: its bd `external_ref` is set.
    fn external(&mut self, id: &str) -> Result<bool, String>;
    /// The open beads that `blocks`-depend on `id`.
    fn blocking_dependents(&mut self, id: &str) -> Result<Vec<String>, String>;
    /// bd's own copy of the planning watermark (`skew::BD_KV_KEY`); `None` while unstamped.
    fn planning_watermark(&mut self) -> Result<Option<u64>, String>;
    /// What the claim rule reads of `id` from the content store; `None` when it holds no such bead.
    fn claim_read(&mut self, id: &str) -> Result<Option<crate::claim_sync::ClaimRead>, String> {
        Err(format!("{id}: this bd reads no claim inputs"))
    }
}

/// Why `kind` may not end the external bead `id`, as an answer; `None` when it may go ahead or
/// the bead is not external. A bd that cannot say refuses too — an unreadable origin is not
/// permission to drop.
fn external_refusal(
    bd: &mut dyn Bd,
    id: &str,
    kind: &BeadEventKind,
    reason: &str,
    verb: &str,
) -> Option<Answer> {
    match bd.external(id) {
        Ok(false) => None,
        Ok(true) => lifecycle::provenance::refuse_external(kind, reason).map(|why| Answer {
            code: REFUSED,
            stderr: format!("spira-lc {verb}: {id}: {why} — nothing closed\n"),
            ..Default::default()
        }),
        Err(e) => Some(Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "spira-lc {verb}: {id}: its origin is unreadable — nothing closed: {}\n",
                e.trim()
            ),
            ..Default::default()
        }),
    }
}

/// `drop <bead-id> <reason> [actor]` — the operator's drop, which for an externally-originated
/// bead must carry a named outcome in `<reason>` (see `provenance::parse_close_reason`).
pub fn drop_cmd(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let kind = BeadEventKind::Drop {
        reason: DropReason::Unwanted,
    };
    if let (Some(id), Some(reason)) = (
        args.first().filter(|s| !s.is_empty()),
        args.get(1).filter(|s| !s.is_empty()),
    ) {
        if let Some(a) = external_refusal(bd, id, &kind, reason, "drop") {
            return a;
        }
    }
    run("drop", args, m)
}

/// `drop-bead <bead-id> --reason <text> [--actor <name>]` — end a work bead as won't-do. Refuses
/// while an open bead still depends on it, takes it out of every unfinished batch, then closes it
/// through [`close`] as DROPPED with the reason. Terminal and rowless beads are refused.
pub fn drop_bead(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    drop_work(args, true, m, bd)
}

/// [`drop_bead`] that releases whatever waits on `id`: for a lane whose items nothing will
/// finish, so a dependent left behind would wait for ever.
pub fn drop_releasing_dependents(
    id: &str,
    reason: &str,
    actor: &str,
    m: &mut dyn Machine,
    bd: &mut dyn Bd,
) -> Answer {
    let args = [id, "--reason", reason, "--actor", actor].map(String::from);
    drop_work(&args, false, m, bd)
}

fn drop_work(args: &[String], guard: bool, m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    const USE: &str = "drop-bead <bead-id> --reason <text> [--actor <name>]";
    let (mut id, mut reason, mut actor) = (None, None, "drop".to_string());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--reason" => reason = args.get(i + 1).cloned(),
            "--actor" => actor = args.get(i + 1).cloned().unwrap_or_default(),
            a if !a.starts_with('-') && id.is_none() => {
                id = Some(a.to_string());
                i += 1;
                continue;
            }
            _ => return usage(USE),
        }
        i += 2;
    }
    let (Some(id), Some(reason)) = (
        id.filter(|s| !s.is_empty()),
        reason
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty()),
    ) else {
        return usage(USE);
    };
    if actor.is_empty() {
        return usage(USE);
    }
    let refused = |why: String| Answer {
        code: REFUSED,
        stderr: format!("spira-lc drop-bead: {id}: {why} — nothing dropped\n"),
        ..Default::default()
    };
    match show_cause(m, &id) {
        Err((NO_ROW, _)) => return refused("has no lifecycle row, so it is not a work bead".into()),
        Err((rc, why)) => return Answer { code: rc, stderr: format!("spira-lc drop-bead: {id}: cannot read the lifecycle row: {why} — nothing dropped\n"), ..Default::default() },
        Ok(v) => {
            let state = bead_field(&v, "state");
            if matches!(state.as_str(), "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE") {
                return refused(format!("is already {state}"));
            }
        }
    }
    match bd.blocking_dependents(&id) {
        Ok(d) if guard && !d.is_empty() => {
            return refused(format!(
                "{} would be released without a decision: {}",
                if d.len() == 1 {
                    "an open dependent"
                } else {
                    "open dependents"
                },
                d.join(", ")
            ))
        }
        Ok(_) => {}
        Err(e) => {
            return Answer {
                code: CANNOT_TELL,
                stderr: format!(
                "spira-lc drop-bead: {id}: its dependents are unreadable — nothing dropped: {}\n",
                e.trim()
            ),
                ..Default::default()
            }
        }
    }
    let (rc, out) = m.call(&["batches-of".into(), id.clone()]);
    if rc != 0 {
        return Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "spira-lc drop-bead: {id}: its batches are unreadable — nothing dropped\n"
            ),
            ..Default::default()
        };
    }
    let batches: Vec<Value> = serde_json::from_str(out.trim()).unwrap_or_default();
    for b in &batches {
        let (batch, state, version) = (s(b, "batch_id"), s(b, "state"), s(b, "version"));
        let (rc, out) = m.call(&[
            "eject-member".into(),
            batch.clone(),
            "--bead-id".into(),
            id.clone(),
            "--expect".into(),
            state.clone(),
            "--version".into(),
            version,
            "--actor".into(),
            actor.clone(),
            "--reason".into(),
            format!("dropped: {reason}"),
        ]);
        if rc != 0 {
            return Answer { code: if rc == REFUSED { REFUSED } else { CANNOT_TELL }, stderr: format!("spira-lc drop-bead: {id}: could not leave batch {batch} ({state}): {} — nothing dropped\n", out.trim()), ..Default::default() };
        }
    }
    let close_args = vec![
        id.clone(),
        "--reason".into(),
        reason,
        "--dropped".into(),
        "--actor".into(),
        actor,
    ];
    close(&close_args, m, bd, &mut |_| Err("no reason file".into()))
}

/// `drop-row <bead-id>` — remove the lifecycle row of a bead whose kind has none (an ask, event or
/// proposal) without touching the content bead. Refuses a work bead: its row is its state.
pub fn drop_row(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let [id] = args else {
        return usage("drop-row <bead-id>");
    };
    let refused = |why: String| Answer {
        code: REFUSED,
        stderr: format!("spira-lc drop-row: {id}: {why} — nothing removed\n"),
        ..Default::default()
    };
    match show_cause(m, id) {
        Err((NO_ROW, _)) => {
            return Answer {
                stdout: format!("drop-row: {id} has no lifecycle row\n"),
                code: APPLIED,
                ..Default::default()
            }
        }
        Err((rc, why)) => {
            return Answer {
                code: rc,
                stderr: format!(
                "spira-lc drop-row: {id}: cannot read the lifecycle row: {why} — nothing removed\n"
            ),
                ..Default::default()
            }
        }
        Ok(_) => {}
    }
    match bd.issue_type(id) {
        Ok(t) if spira_config::nonwork::is_work_type(Some(&t)) => {
            return refused(format!("is a {t} bead, a work kind whose row is its state"))
        }
        Ok(_) => {}
        Err(e) => {
            return Answer {
                code: CANNOT_TELL,
                stderr: format!(
                    "spira-lc drop-row: {id}: its kind is unreadable — nothing removed: {}\n",
                    e.trim()
                ),
                ..Default::default()
            }
        }
    }
    let (rc, out) = m.call(&["delete-bead-row".into(), id.clone()]);
    if rc != 0 {
        return Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "spira-lc drop-row: {id}: the row delete failed: {}\n",
                out.trim()
            ),
            ..Default::default()
        };
    }
    Answer {
        code: APPLIED,
        stdout: format!("drop-row: {id} lifecycle row removed\n"),
        ..Default::default()
    }
}

/// `reopen <id> [cause] [actor]` — the one door for handing a bead back (sp-swh8b8), the mirror of
/// [`close`]: the row records the transition its state implies FIRST (see the caller verb's
/// table), and only then is the store reopened, so bd never says open while the row says done.
/// A bead with no row and no other owner (an insight: bd is its only state) is reopened in the
/// store alone. Terminal, refused or unreadable: nothing is written to the store.
pub fn reopen_cmd(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let Some(id) = args.first().filter(|s| !s.is_empty()) else {
        return usage("reopen <bead-id> [cause] [actor]");
    };
    let cause = args.get(1).cloned().unwrap_or_default();
    let actor = actor_or(args.get(2), "reopen");
    let rowless = match show_cause(m, id) {
        Err((NO_ROW, _)) => true,
        Err((rc, why)) => {
            return Answer {
                code: rc,
                stderr: format!(
                "spira-lc reopen: {id}: cannot read the lifecycle row: {why} — nothing reopened\n"
            ),
                ..Default::default()
            }
        }
        Ok(v) => {
            let a = reopen(m, id, &cause, &actor, &v);
            if a.code != APPLIED {
                return a;
            }
            if crate::settle::owe_reopen(id) {
                return Answer::code(APPLIED);
            }
            false
        }
    };
    if rowless && m.call(&["show-ask".into(), id.clone()]).0 == APPLIED {
        return Answer {
            code: REFUSED,
            stderr: format!("spira-lc reopen: {id} is an ask: its state is its ask record, and a closed ask is not reopened — nothing reopened\n"),
            ..Default::default()
        };
    }
    let settled = if rowless {
        crate::reconcile_content::reopen_unowned(bd, id)
    } else {
        crate::reconcile_content::settle_reopen(m, bd, id).map(|_| ())
    };
    match settled {
        Ok(()) => Answer::code(APPLIED),
        Err(e) => Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "spira-lc reopen: {id}: the row is handed back but the store reopen failed: {}\n",
                e.trim()
            ),
            ..Default::default()
        },
    }
}

const UNLAND_USE: &str =
    "unland <bead-id> <actor> <why> <evidence: the check run and its result> <landing-ref commit>";

/// `unland` — break-glass return of a false landing to READY: the row moves first, then the store
/// is reopened. The machine alone decides which landings qualify.
///
/// Exit: 0 returned · 1 no row · 2 cannot tell, or usage · 3 refused.
pub fn unland(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let [id, actor, reason, evidence, evidence_tip] = args else {
        return usage(UNLAND_USE);
    };
    if id.is_empty() {
        return usage(UNLAND_USE);
    }
    let (state, version) = match show_cause(m, id) {
        Ok(v) => (bead_field(&v, "state"), bead_field(&v, "version")),
        Err((rc, _)) => return cannot_read(rc, "unland", id),
    };
    let refused = |why: String| Answer {
        code: REFUSED,
        stderr: format!("spira-lc unland: {id}: {why} — nothing changed\n"),
        ..Default::default()
    };
    let kind = BeadEventKind::Unlanded {
        break_glass: BreakGlass {
            reason: reason.clone(),
            evidence: evidence.clone(),
            evidence_tip: evidence_tip.clone(),
        },
    };
    let kind = serde_json::to_string(&kind).unwrap_or_default();
    let (rc, out) = event(m, "bead", id, &state, &version, actor, &kind);
    match rc {
        APPLIED => {}
        REFUSED if state != "LANDED" => {
            return refused(format!(
                "{id} is {state}, and the machine takes Unlanded from LANDED only: there is no landing to return (read the row with `spira-lc show {id}`)"
            ))
        }
        // A debug value here is a compare-and-swap refusal: the row is no longer the one read.
        REFUSED if out.contains("Some(") => {
            return refused(format!(
                "the row moved under the unland; read it with `spira-lc show {id}` and send it again"
            ))
        }
        REFUSED => return refused(out.trim().to_string()),
        rc => {
            return Answer {
                code: rc,
                stderr: out,
                ..Default::default()
            }
        }
    }
    let said = Answer::out(APPLIED, format!("spira-lc unland: {id} LANDED -> READY"));
    if crate::settle::owe_reopen(id) {
        return said;
    }
    match crate::reconcile_content::settle_reopen(m, bd, id) {
        Ok(_) => said,
        Err(e) => Answer {
            code: CANNOT_TELL,
            stderr: format!(
                "spira-lc unland: {id}: the row is READY but the store reopen failed: {}; finish it with: spira-lc reopen {id}\n",
                e.trim()
            ),
            ..said
        },
    }
}

/// The terminal event a bead closed in bd with `reason` earns on its lifecycle row:
/// SUPERSEDED when the reason names a successor, DROPPED otherwise. Never LANDED — only
/// the landing path may claim content reached the base.
pub fn terminal_event_for(reason: &str) -> BeadEventKind {
    let lower = reason.to_lowercase();
    if let Some(at) = lower.find("superseded by ") {
        let rest = &reason[at + "superseded by ".len()..];
        let by = rest
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(|c: char| !c.is_alphanumeric());
        if by.contains('-') {
            return BeadEventKind::Supersede { by: by.to_string() };
        }
    }
    BeadEventKind::Drop {
        reason: DropReason::ClosedNoBranch,
    }
}

const RECONCILE_CHUNK: usize = 100;

/// `reconcile-closed [--apply] [<id>...]` — move the READY lifecycle row of every bead bd
/// has closed to the terminal state its close reason earns. Dry run unless `--apply`. With
/// ids, only those; the closers' own hook passes the id it just closed. Only READY rows are
/// touched: a bead that was claimed or submitted ends through the delivery path, which
/// records its own outcome, and is reported, not rewritten.
///
/// Exit: 0 done (or listed) · 2 cannot tell · 3 an event was refused (an ask hold, a lost race).
pub fn reconcile_closed(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let apply = args.iter().any(|a| a == "--apply");
    if let Some(bad) = args.iter().find(|a| a.starts_with('-') && *a != "--apply") {
        return usage(&format!(
            "reconcile-closed [--apply] [<bead-id>...] (unknown flag {bad})"
        ));
    }
    let only: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let rows = match spira_lc::list_pages(&["--state", "READY"], |a| m.call(a)) {
        Ok(rows) => rows,
        Err(e) => {
            return Answer {
                code: CANNOT_TELL,
                stderr: format!("spira-lc reconcile-closed: {e}\n"),
                ..Default::default()
            }
        }
    };
    let ready: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            s(r, "state") == "READY"
                && (only.is_empty() || only.iter().any(|i| **i == s(r, "bead_id")))
        })
        .collect();
    let ids: Vec<String> = ready.iter().map(|r| s(r, "bead_id")).collect();
    let mut closed = BTreeMap::new();
    for chunk in ids.chunks(RECONCILE_CHUNK) {
        match bd.closed(chunk) {
            Ok(v) => closed.extend(v),
            Err(e) => {
                return Answer {
                    code: CANNOT_TELL,
                    stderr: format!("spira-lc reconcile-closed: bd unreadable: {}\n", e.trim()),
                    ..Default::default()
                }
            }
        }
    }
    let (mut lines, mut code, mut done) = (Vec::new(), APPLIED, 0usize);
    for r in ready {
        let id = s(r, "bead_id");
        let Some(reason) = closed.get(&id) else {
            continue;
        };
        let kind = terminal_event_for(reason);
        if apply {
            if let Some(a) = external_refusal(bd, &id, &kind, reason, "reconcile-closed") {
                lines.push(format!("refused {id}: {}", a.stderr.trim()));
                code = REFUSED;
                continue;
            }
        }
        let to = if matches!(kind, BeadEventKind::Supersede { .. }) {
            "SUPERSEDED"
        } else {
            "DROPPED"
        };
        let why = reason.lines().next().unwrap_or("").trim();
        if !apply {
            lines.push(format!("would move {id} READY -> {to} ({why})"));
            done += 1;
            continue;
        }
        let (version, kind_json) = (
            s(r, "version"),
            serde_json::to_string(&kind).unwrap_or_default(),
        );
        match event(
            m,
            "bead",
            &id,
            "READY",
            &version,
            "reconcile-closed",
            &kind_json,
        )
        .0
        {
            APPLIED => {
                lines.push(format!("moved {id} READY -> {to} ({why})"));
                done += 1;
            }
            rc => {
                lines.push(format!("refused {id}: event exit {rc}"));
                code = REFUSED;
            }
        }
    }
    lines.push(format!(
        "reconcile-closed: {done} {}",
        if apply {
            "moved"
        } else {
            "would move (dry run; --apply to write)"
        }
    ));
    Answer::out(code, lines.join("\n"))
}

/// `reconcile-epics [--apply] [<id>...]` — reconcile-content under its older name. An epic has
/// no lifecycle record, so there is no epic row to move; its bd close is reconcile-content's.
pub fn reconcile_epics(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    reconcile_content(args, m, bd)
}

pub use crate::reconcile_content::reconcile_content;

/// `drop-orphans [--apply | --dry-run] [<id>...]` — move the READY lifecycle row of every key bd has no
/// bead for to DROPPED. Dry run unless `--apply`, which the skew guard must clear. A row is never deleted (spira_lc holds no
/// DELETE); DROPPED takes it off READY and keeps its history. Without ids, a bd that knows
/// none of the READY rows is read as bd misreading, not as every row being an orphan.
///
/// Exit: 0 done (or listed) · 2 cannot tell · 3 an event was refused.
pub fn drop_orphans(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let apply = args.iter().any(|a| a == "--apply");
    if let Some(bad) = args
        .iter()
        .find(|a| a.starts_with('-') && *a != "--apply" && *a != "--dry-run")
    {
        return usage(&format!(
            "drop-orphans [--apply | --dry-run] [<bead-id>...] (unknown flag {bad})"
        ));
    }
    if apply && args.iter().any(|a| a == "--dry-run") {
        return usage(
            "drop-orphans [--apply | --dry-run] [<bead-id>...] (--apply and --dry-run together)",
        );
    }
    let only: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let cannot = |why: String| Answer {
        code: CANNOT_TELL,
        stderr: format!("spira-lc drop-orphans: {why}\n"),
        ..Default::default()
    };
    let rows = match spira_lc::list_pages(&["--state", "READY"], |a| m.call(a)) {
        Ok(rows) => rows,
        Err(e) => return cannot(e),
    };
    let ready: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            s(r, "state") == "READY"
                && (only.is_empty() || only.iter().any(|i| **i == s(r, "bead_id")))
        })
        .collect();
    let ids: Vec<String> = ready.iter().map(|r| s(r, "bead_id")).collect();
    let mut known = std::collections::BTreeSet::new();
    for chunk in ids.chunks(RECONCILE_CHUNK) {
        match bd.known(chunk) {
            Ok(v) => known.extend(v),
            Err(e) => return cannot(format!("bd unreadable: {}", e.trim())),
        }
    }
    if only.is_empty() && !ids.is_empty() && known.is_empty() {
        return cannot("bd knows none of the READY rows; refusing to drop them all".into());
    }
    if apply {
        if let Err((code, why)) = crate::skew::guard(m) {
            return Answer {
                code,
                stderr: format!("spira-lc drop-orphans: {why}\n"),
                ..Default::default()
            };
        }
    }
    let (mut lines, mut code, mut done) = (Vec::new(), APPLIED, 0usize);
    for r in ready {
        let id = s(r, "bead_id");
        if known.contains(&id) {
            continue;
        }
        if !apply {
            lines.push(format!(
                "would move {id} READY -> DROPPED (no bead in the store)"
            ));
            done += 1;
            continue;
        }
        let (version, kind_json) = (
            s(r, "version"),
            serde_json::to_string(&BeadEventKind::Drop {
                reason: DropReason::ClosedNoBranch,
            })
            .unwrap_or_default(),
        );
        match event(
            m,
            "bead",
            &id,
            "READY",
            &version,
            "drop-orphans",
            &kind_json,
        )
        .0
        {
            APPLIED => {
                lines.push(format!(
                    "moved {id} READY -> DROPPED (no bead in the store)"
                ));
                done += 1;
            }
            rc => {
                lines.push(format!("refused {id}: event exit {rc}"));
                code = REFUSED;
            }
        }
    }
    lines.push(format!(
        "drop-orphans: {done} {}",
        if apply {
            "moved"
        } else {
            "would move (dry run; --apply to write)"
        }
    ));
    Answer::out(code, lines.join("\n"))
}

/// `unclaim <id> <actor>` — a dwarf hands back a bead it still holds (lib.sh
/// `release_own_claim`).
///
/// The lifecycle row IS the claim and the only record touched: a row WORKING under `actor`
/// gets `Release`; a row WORKING under anyone else is refused, because a sweep that reaped
/// this dwarf may already have handed the bead on; a row past WORKING means the claim is
/// already over. bd is not written — nothing reads its assignee.
///
/// Exit: 0 released, or nothing held · 1 not this actor's claim, or no such bead · 2 cannot
/// tell, or usage.
pub fn unclaim(args: &[String], m: &mut dyn Machine) -> Answer {
    let (Some(id), Some(actor)) = (
        args.first().filter(|s| !s.is_empty()),
        args.get(1).filter(|s| !s.is_empty()),
    ) else {
        return usage("unclaim <bead-id> <actor>");
    };
    let refuse = |why: String| Answer {
        code: NO_ROW,
        stderr: format!("spira-lc unclaim: {id}: {why}\n"),
        ..Default::default()
    };
    let v = match show(m, id) {
        Ok(v) => v,
        Err(NO_ROW) => return refuse("no lifecycle row".into()),
        Err(rc) => return Answer::code(rc),
    };
    let (state, version, holder) = (
        bead_field(&v, "state"),
        bead_field(&v, "version"),
        bead_field(&v, "holder"),
    );
    if state != "WORKING" {
        return Answer::code(APPLIED);
    }
    if holder != *actor {
        return refuse(format!("held by {holder:?}, not {actor}"));
    }
    match event(
        m,
        "bead",
        id,
        &state,
        &version,
        actor,
        &serde_json::to_string(&BeadEventKind::Release).unwrap_or_default(),
    )
    .0
    {
        APPLIED => Answer::code(APPLIED),
        REFUSED => refuse("the release lost a race with another writer".into()),
        rc => Answer::code(rc),
    }
}

/// `close-epic <id> <reason>` — close an EPIC bead in bd once every child is terminal. An epic
/// has no lifecycle record, so nothing is written to the control plane. Refuses anything that is
/// not an epic, and an epic with a child that is not terminal.
///
/// Exit: 0 closed · 2 cannot tell (bd or the machine unreadable, or the close failed) · 3 refused
/// (not an epic, or a child still open).
pub fn close_epic(args: &[String], m: &mut dyn Machine, bd: &mut dyn Bd) -> Answer {
    let (Some(id), Some(reason)) = (args.first().filter(|s| !s.is_empty()), args.get(1)) else {
        return usage("close-epic <bead-id> <reason>");
    };
    match bd.issue_type(id) {
        Err(e) => Answer { code: CANNOT_TELL, stderr: format!("spira-lc close-epic: cannot read {id}: {}\n", e.trim()), ..Default::default() },
        Ok(t) if t != "epic" => Answer {
            code: REFUSED,
            stderr: format!("spira-lc close-epic: {id} is a {t}, not an epic — a work bead ends through the lifecycle machine, never a bd close\n"),
            ..Default::default()
        },
        Ok(_) => crate::reconcile_content::settle_epic(m, bd, id, reason),
    }
}

/// `close <id> (--reason R | --reason-file F|-) [--superseded-by X | --landing | --delivered] [--actor A]` — the one
/// door for closing a bead (sp-3fue0j). The lifecycle machine records the end FIRST — an open
/// ask is withdrawn, then SUPERSEDED (a successor named by `--superseded-by` or in the reason)
/// or DROPPED — and only then is the store closed, so a closed bead can never sit READY on
/// its row again (237 did on 2026-10-06, closed by raw `bd close` from ten callers). A row
/// already terminal (a landing recorded LANDED before its close) gets no event; a bead with
/// no row has no state to diverge, and is closed in the store alone. `--landing` is the landing
/// path's close: the delivery records LANDED itself (it may close first), so the row gets no
/// event — and a row that is not in delivery or LANDED is refused, so no other caller can use it
/// to close around the machine. `--delivered` ends work delivered by hand as DONE carrying the
/// reason (a READY or WORKING bead; a DROPPED one is corrected to DONE). `reason_file` reads
/// `--reason-file`'s argument (`-` is stdin) — injected so the composition is testable.
///
/// A bead with a row is closed in the store AFTER the answer: the answer carries it in `owed`,
/// and reconcile-content closes it if that write fails.
///
/// Exit: 0 once the row is terminal · 2 cannot tell (usage, or the row unreadable or the event's
/// outcome unknown; a rowless bead's store close failing) · 3 refused (the event lost its CAS:
/// nothing is closed, the store is left as it was).
pub fn close(
    args: &[String],
    m: &mut dyn Machine,
    bd: &mut dyn Bd,
    reason_file: &mut dyn FnMut(&str) -> Result<String, String>,
) -> Answer {
    const USE: &str = "close <bead-id> (--reason <text> | --reason-file <file|->) [--superseded-by <id> | --landing | --delivered | --dropped | --cleared] [--actor <name>]";
    let mut id = None;
    let (mut reason, mut by, mut actor, mut landing, mut delivered, mut dropped, mut cleared) =
        (None, None, "close".to_string(), false, false, false, false);
    let mut i = 0;
    while i < args.len() {
        let val = args.get(i + 1).cloned();
        match args[i].as_str() {
            "--landing" => {
                landing = true;
                i += 1;
                continue;
            }
            "--delivered" => {
                delivered = true;
                i += 1;
                continue;
            }
            "--dropped" => {
                dropped = true;
                i += 1;
                continue;
            }
            "--cleared" => {
                cleared = true;
                i += 1;
                continue;
            }
            "--reason" => reason = val,
            "--reason-file" => match val.map(|f| reason_file(&f)) {
                Some(Ok(t)) => reason = Some(t),
                Some(Err(e)) => {
                    return Answer {
                        code: CANNOT_TELL,
                        stderr: format!("spira-lc close: --reason-file: {e}\n"),
                        ..Default::default()
                    }
                }
                None => return usage(USE),
            },
            "--superseded-by" => by = val,
            "--actor" => actor = val.unwrap_or_default(),
            a if !a.starts_with('-') && id.is_none() => {
                id = Some(a.to_string());
                i += 1;
                continue;
            }
            _ => return usage(USE),
        }
        i += 2;
    }
    let (Some(id), Some(reason)) = (
        id.filter(|s| !s.is_empty()),
        reason
            .map(|r| r.trim_end().to_string())
            .filter(|r| !r.is_empty()),
    ) else {
        return usage(USE);
    };
    if actor.is_empty()
        || (landing && by.is_some())
        || (delivered && (landing || by.is_some()))
        || (dropped && (landing || delivered || by.is_some()))
        || (cleared && (landing || delivered || dropped || by.is_some()))
    {
        return usage(USE);
    }
    let asked_about = match bd.work_beads(&id) {
        Ok(w) => w,
        Err(e) => {
            return Answer {
                code: CANNOT_TELL,
                stderr: format!(
                    "spira-lc close: {id}: its labels are unreadable — nothing closed: {}\n",
                    e.trim()
                ),
                ..Default::default()
            }
        }
    };
    let mut rowless = false;
    let mut row_terminal = false;
    match show_cause(m, &id) {
        Err((NO_ROW, _)) => rowless = true,
        Err((rc, why)) => {
            return Answer {
                code: rc,
                stderr: format!(
                    "spira-lc close: {id}: cannot read the lifecycle row: {why} — nothing closed\n"
                ),
                ..Default::default()
            }
        }
        Ok(v) => {
            let (mut state, mut version) = (bead_field(&v, "state"), bead_field(&v, "version"));
            if state.is_empty() || version.is_empty() {
                return Answer {
                    code: CANNOT_TELL,
                    stderr: format!("spira-lc close: {id}: unreadable row\n"),
                    ..Default::default()
                };
            }
            let terminal = matches!(state.as_str(), "LANDED" | "SUPERSEDED" | "DROPPED" | "DONE");
            row_terminal = terminal || !landing;
            if delivered && state == "DROPPED" {
                let ev = serde_json::to_string(&BeadEventKind::Done {
                    delivers: reason.clone(),
                })
                .unwrap_or_default();
                match event(
                    m,
                    "bead",
                    &id,
                    &state,
                    &version,
                    lifecycle::bead::DELIVERED_CORRECTION_ACTOR,
                    &ev,
                ) {
                    (APPLIED, _) => {}
                    (rc, out) => {
                        return Answer {
                            code: rc,
                            stderr: format!(
                            "spira-lc close: {id}: DROPPED -> DONE refused ({}) — nothing closed\n",
                            out.trim()
                        ),
                            ..Default::default()
                        }
                    }
                }
            } else if landing {
                if !matches!(
                    state.as_str(),
                    "SUBMITTED" | "CERTIFIED" | "IN_DELIVERY" | "LANDED"
                ) {
                    return Answer {
                        code: REFUSED,
                        stderr: format!("spira-lc close --landing: {id} is {state}, not in delivery — nothing closed\n"),
                        ..Default::default()
                    };
                }
            } else if !terminal {
                if actor == "mail" && !reason.trim_start().to_lowercase().starts_with("drop") {
                    return Answer {
                        code: REFUSED,
                        stderr: format!("spira-lc close: {id}: a work bead in {state} is not closed by a mail reply — only an explicit DROP from the operator drops it\n"),
                        ..Default::default()
                    };
                }
                if actor == "incident" && state == "WORKING" {
                    return Answer {
                        code: REFUSED,
                        stderr: format!("spira-lc close: {id}: a work bead in {state} is not closed by incident — a builder holds it\n"),
                        ..Default::default()
                    };
                }
                let kind = match by.as_deref().filter(|b| !b.is_empty()) {
                    Some(b) => BeadEventKind::Supersede { by: b.to_string() },
                    None if delivered => BeadEventKind::Done {
                        delivers: reason.clone(),
                    },
                    None if dropped => BeadEventKind::Drop {
                        reason: DropReason::Unwanted,
                    },
                    None if cleared => BeadEventKind::Drop {
                        reason: DropReason::Cleared,
                    },
                    None => terminal_event_for(&reason),
                };
                if let Some(a) = external_refusal(bd, &id, &kind, &reason, "close") {
                    return a;
                }
                if holds_of(v.get("bead").and_then(|b| b.get("holds")))
                    .iter()
                    .any(|h| h == "ask")
                {
                    let ev =
                        serde_json::to_string(&BeadEventKind::AskWithdrawn).unwrap_or_default();
                    match event(m, "bead", &id, &state, &version, &actor, &ev).0 {
                        APPLIED => match show(m, &id) {
                            Ok(v) => (state, version) = (bead_field(&v, "state"), bead_field(&v, "version")),
                            Err(rc) => return Answer::code(rc),
                        },
                        rc => return Answer { code: rc, stderr: format!("spira-lc close: {id}: withdrawing its ask was refused — nothing closed\n"), ..Default::default() },
                    }
                }
                let ev = serde_json::to_string(&kind).unwrap_or_default();
                match event(m, "bead", &id, &state, &version, &actor, &ev) {
                    (APPLIED, _) => {}
                    (rc, out) => {
                        return Answer { code: rc, stderr: format!("spira-lc close: {id}: {state} -> terminal refused ({}) — nothing closed\n", out.trim()), ..Default::default() }
                    }
                }
            }
        }
    }
    let mut owed_ask = None;
    if rowless {
        // An ask this close did not itself withdraw has a record that never saw `reason`.
        let said = match close_ask_row(&id, &reason, &actor, m) {
            Ok(already_closed) => already_closed.then_some(reason.as_str()),
            Err(a) => return a,
        };
        let settled = match crate::reconcile_content::owed_ask_close(m, &id, said) {
            Ok(Some(owed)) => {
                owed_ask = Some(owed);
                Ok(())
            }
            Ok(None) => crate::reconcile_content::close_unowned(bd, &id, &reason),
            Err(e) => Err(e),
        };
        if let Err(e) = settled {
            return Answer {
                code: CANNOT_TELL,
                stderr: format!("spira-lc close: {id}: the control plane records the end but the store close failed: {}\n", e.trim()),
                ..Default::default()
            };
        }
    }
    let mut ans = withdraw_named_asks(&id, &asked_about, &actor, m);
    if !rowless && row_terminal && ans.code == APPLIED {
        ans.owed = vec![(id, reason)].into();
    } else if let Some(owed) = owed_ask {
        ans.owed = vec![owed].into();
    }
    ans
}

/// A bead with no bead row may be an ask: its own machine records the close. Exit 1 (no ask
/// row either: an alert, an insight) and 3 (already closed) are nothing to record; `Ok(true)`
/// is the latter.
fn close_ask_row(id: &str, reason: &str, actor: &str, m: &mut dyn Machine) -> Result<bool, Answer> {
    let args: Vec<String> = [
        "close-ask",
        id,
        "--exit",
        "withdrawn",
        "--quote",
        reason,
        "--actor",
        actor,
    ]
    .iter()
    .map(|x| x.to_string())
    .collect();
    match m.call(&args) {
        (0 | 1, _) => Ok(false),
        (REFUSED, _) => Ok(true),
        (rc, out) => Err(Answer {
            code: rc,
            stderr: format!(
                "spira-lc close: {id} is closed but its ask row was not: {}\n",
                out.trim()
            ),
            ..Default::default()
        }),
    }
}

/// Closing an ask lifts the ask hold on each work bead it names and moves nothing else on
/// them: a work bead ends only through its own close.
fn withdraw_named_asks(
    ask: &str,
    work_beads: &[String],
    actor: &str,
    m: &mut dyn Machine,
) -> Answer {
    for w in work_beads {
        match with_row(m, w, actor, |_| Ok(BeadEventKind::AskWithdrawn)) {
            Answer {
                code: APPLIED | NO_ROW | REFUSED,
                ..
            } => {}
            a => {
                return Answer {
                    code: CANNOT_TELL,
                    stderr: format!(
                    "spira-lc close: {ask} is closed but the ask hold on {w} was not lifted: {}",
                    a.stderr
                ),
                    ..Default::default()
                }
            }
        }
    }
    Answer::code(APPLIED)
}

#[cfg(test)]
mod tests;

// Test support, under a `tests/` directory: lifecycle-guard reads a file there as test code.
#[cfg(test)]
mod ownership_tests;
#[cfg(test)]
#[path = "callers/tests/world.rs"]
pub(crate) mod world;
