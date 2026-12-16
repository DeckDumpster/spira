//! The dwarf semantic layer (design §3.5): show/note/submit/done/blocked/file-followup/
//! split/superseded-by, dispatched from the same socket and `Conn` as show/list/history/
//! event. This dispatch is itself generic — it acts on whatever bead id its first
//! argument names, like every other spira-lc verb — because binding to one called bead
//! is the `work` client crate's job (a separate, thinner binary that never links a direct
//! DB connection at all), not this service's. See main.rs's `dispatch` for the socket path
//! this shares with `show`/`list`/`history`/`event`.
//!
//! Deploys inert: nothing calls `work` over the socket yet.

use lifecycle::bead::{self, BeadEventKind, HoldKind};
use lifecycle::reason::HoldCause;

use crate::content_sql;
use crate::{flag, CANNOT_TELL, REFUSED};

pub mod submit_steps;

pub fn dispatch(args: &[String]) -> (i32, String) {
    dispatch_in(args, crate::plan::serving(), &mut crate::source_check::Live)
}

/// [`dispatch`], with whether this process is the serving one, and what the source check reads
/// and writes, named by the caller.
pub(crate) fn dispatch_in(
    args: &[String],
    serving: bool,
    checked: &mut dyn crate::source_check::World,
) -> (i32, String) {
    let Some(bead_id) = args.first() else {
        return (CANNOT_TELL, "work: missing <bead-id>".into());
    };
    let Some(verb) = args.get(1) else {
        return (CANNOT_TELL, "work: missing <verb>".into());
    };
    let (rest, asked) = take_ask(verb, &args[2..]);
    let rest = &rest[..];
    // The persona gate (sp-st0mm): every verb, before anything it does.
    if let Err(refusal) = gate(verb, rest) {
        return refusal;
    }
    if let (true, Some((attempt, _))) = (serving, asked) {
        return submit_ask(&attempt);
    }
    if serving && recorded_for_scheduler(verb, rest) {
        return record(bead_id, args);
    }
    run(bead_id, verb, rest, checked)
}

const ASK_ATTEMPT_FLAG: &str = "--ask-attempt";
const ASK_ID_FLAG: &str = "--ask-id";

/// A `submit`'s ask identity, and the arguments without it. Only the session's door adds these
/// two flags; any other submit has none.
fn take_ask(verb: &str, rest: &[String]) -> (Vec<String>, Option<(String, String)>) {
    let at = |flag: &str| rest.iter().position(|a| a == flag);
    let (Some(a), Some(i)) = (at(ASK_ATTEMPT_FLAG), at(ASK_ID_FLAG)) else {
        return (rest.to_vec(), None);
    };
    if verb != "submit" || a + 1 >= rest.len() || i + 1 >= rest.len() {
        return (rest.to_vec(), None);
    }
    let found = (rest[a + 1].clone(), rest[i + 1].clone());
    let kept = rest
        .iter()
        .enumerate()
        .filter(|(n, _)| ![a, a + 1, i, i + 1].contains(n))
        .map(|(_, v)| v.clone())
        .collect();
    (kept, Some(found))
}

/// Sends the submit ask `attempt` holds, answering as a recorded request would: its id, or why
/// it was not recorded or what it settled.
fn submit_ask(attempt: &str) -> (i32, String) {
    use crate::control::state::submit_asks::send;
    use lifecycle::attempt::AskState;
    let store = match crate::control::served::store() {
        Ok(s) => s,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    let request = crate::control::served::call_request_id();
    let call = crate::control::state::Call {
        now: crate::db::now_epoch(),
        request: &request,
        inputs: &*crate::control::claimable::LIVE,
    };
    match send(&store, attempt, &|| unrunnable("submit"), &call) {
        Err(refusal) => refusal,
        Ok(sent) => match (sent.state, sent.receipt) {
            (AskState::Unapplied, Some(id)) if sent.answer.is_none() => (0, queued_answer(&id)),
            (AskState::Applied, _) => (0, format!("submit {} is applied", sent.ask)),
            (AskState::Refused, _) => (REFUSED, sent.text),
            (AskState::Unapplied, _) => (REFUSED, sent.text),
        },
    }
}

/// The verb's handler, run in the calling process: `lc-serve` for a verb that starts no program,
/// the `work-exec` process for one that does.
fn run(
    bead_id: &str,
    verb: &str,
    rest: &[String],
    checked: &mut dyn crate::source_check::World,
) -> (i32, String) {
    match verb {
        "show" => cmd_show(bead_id),
        "note" => cmd_note(bead_id, rest),
        "submit" => cmd_submit(bead_id, rest),
        "done" => cmd_done(bead_id, rest),
        "blocked" => cmd_blocked(bead_id, rest),
        "sheet" => cmd_sheet(bead_id, rest),
        "file-followup" => cmd_file(bead_id, rest, "file-followup"),
        "split" => cmd_file(bead_id, rest, "split"),
        "verdict" => cmd_verdict(bead_id, rest),
        "source-verdict" => cmd_source_verdict(bead_id, rest, checked),
        "issue-match" => cmd_issue_match(bead_id, rest),
        "superseded-by" => match crate::cutover::row_prefix() {
            Ok(prefix) => cmd_superseded_by(&prefix, bead_id, rest),
            Err(e) => (CANNOT_TELL, format!("cannot tell: work {verb}: {e}")),
        },
        "stack-on" => match crate::cutover::row_prefix() {
            Ok(prefix) => cmd_stack_on(&prefix, bead_id, rest),
            Err(e) => (CANNOT_TELL, format!("cannot tell: work {verb}: {e}")),
        },
        "ack" => cmd_ack(bead_id, rest),
        "logs" => cmd_logs(bead_id, rest),
        "cite-check" => cmd_cite_check(bead_id, rest, &mut |ids| crate::callers::Bd::known(&mut crate::bd::LiveBd, ids)),
        "fence" => cmd_fence(rest),
        COMPILE_VERB => cmd_compile(bead_id, rest),
        "skuld-file" => cmd_skuld_file(rest),
        "skuld-amend" => cmd_skuld_amend(rest),
        "skuld-redraft" => cmd_skuld_redraft(rest),
        "skuld-decline" => cmd_skuld_decline(rest),
        "skuld-held" => cmd_skuld_held(rest),
        other if LANE_VERBS.contains(&other) => cmd_lane(bead_id, other, rest),
        other => (
            CANNOT_TELL,
            format!("work: unknown verb {other:?} (want show, note, submit, done, blocked, file-followup, split, superseded-by, stack-on, ack, logs, cite-check, issue-match, {})", LANE_VERBS.join(", ")),
        ),
    }
}

/// `work cite-check -`: the message on stdin, judged by the bound bead's own id prefix.
fn cmd_cite_check(
    bead_id: &str,
    rest: &[String],
    known: &mut spira_config::cite::Lookup<'_>,
) -> (i32, String) {
    let Some(message) = split_reserved(rest).stdin else {
        return (
            CANNOT_TELL,
            "work cite-check: usage: work cite-check - (the commit message on stdin)".into(),
        );
    };
    crate::cite_check::message_verdict(
        &message,
        bead_id.split('-').next().unwrap_or_default(),
        known,
    )
}

fn require_actor(args: &[String]) -> Result<String, (i32, String)> {
    flag(args, "--actor").ok_or((CANNOT_TELL, "work: --actor is required".to_string()))
}

fn cmd_show(bead_id: &str) -> (i32, String) {
    let text = match crate::bd::show(bead_id) {
        Ok(text) => text,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    let text = match crate::bd::metadata(bead_id) {
        Ok(held) => match held.get(::bead::sheet::KEY).and_then(|v| v.as_str()) {
            Some(sheet) => format!("{}\n{text}", ::bead::sheet::section(sheet)),
            None => text,
        },
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    match crate::plane::read(&[s("show"), bead_id.to_string()]) {
        (0, row) => {
            let facts = crate::facts::read(
                &[bead_id.to_string()],
                &[spira_config::fact_kind::EJECT_FAILURE.to_string()],
                None,
            )
            .map(crate::facts::shape);
            (
                0,
                with_logs(show_text(&text, &row, facts), kept_entries(bead_id).len()),
            )
        }
        (1, _) => (0, format!("{text}\nLIFECYCLE: no row\n")),
        (_, e) => (CANNOT_TELL, e),
    }
}

const LOGS_KIND: &str = spira_config::fact_kind::SEND_BACK_LOGS.as_str();

fn with_logs(text: String, kept: usize) -> String {
    if kept == 0 {
        text
    } else {
        format!("{text}LOGS: {kept} kept — work logs\n")
    }
}

/// The bead's `send-back-logs` facts, newest first: (epoch, actor, entry id).
fn kept_entries(bead_id: &str) -> Vec<(i64, String, String)> {
    let rows = crate::facts::read(&[bead_id.to_string()], &[LOGS_KIND.to_string()], None)
        .unwrap_or_default();
    entries_of(&rows)
}

fn entries_of(rows: &[serde_json::Value]) -> Vec<(i64, String, String)> {
    let text = |r: &serde_json::Value, k: &str| {
        r.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string()
    };
    let mut out: Vec<(i64, String, String)> = rows
        .iter()
        .filter(|r| text(r, "event_type") == LOGS_KIND)
        .map(|r| {
            (
                text(r, "at").parse().unwrap_or(0),
                text(r, "actor"),
                text(r, "new_value"),
            )
        })
        .collect();
    out.reverse();
    out
}

/// `work logs [<entry> <file>]`: the entries this bead's own facts name, or one file of one.
fn cmd_logs(bead_id: &str, args: &[String]) -> (i32, String) {
    let run = match spira_config::process::cfg("SPIRA_RUN") {
        Ok(r) => r,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    let rows = match crate::facts::read(&[bead_id.to_string()], &[LOGS_KIND.to_string()], None) {
        Ok(r) => r,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    logs_out(
        &rows,
        std::path::Path::new(&run),
        &split_reserved(args).args,
    )
}

fn logs_out(rows: &[serde_json::Value], run: &std::path::Path, args: &[String]) -> (i32, String) {
    use spira_config::sendback;
    let kept = entries_of(rows);
    match args {
        [] if kept.is_empty() => (0, "no send-back logs kept for this bead\n".into()),
        [] => {
            let mut out = String::new();
            for (at, actor, id) in &kept {
                out += &format!("{} {actor} {id}\n", crate::callers::fmt_utc(*at));
                match sendback::list(run, id) {
                    Ok(files) => files
                        .iter()
                        .for_each(|(f, n)| out += &format!("    {f} {n} bytes\n")),
                    Err(e) => out += &format!("    ({e})\n"),
                }
            }
            (0, out)
        }
        [id, file] => {
            if !kept.iter().any(|(_, _, k)| k == id) {
                return (REFUSED, format!("work logs: {id:?} is not an entry this bead's facts name; `work logs` lists them"));
            }
            match sendback::read(run, id, file) {
                Ok(bytes) => (0, String::from_utf8_lossy(&bytes).into_owned()),
                Err(e) => (REFUSED, format!("work logs: {e}")),
            }
        }
        _ => (
            CANNOT_TELL,
            "work logs: usage: work logs [<entry> <file>]".into(),
        ),
    }
}

/// bd's `show` text with its status word replaced by the lifecycle state, then the row itself:
/// a session reads the machine's state, never bd's status, as where the bead stands.
fn with_lifecycle(bd_text: &str, show_json: &str) -> String {
    let row: serde_json::Value = serde_json::from_str(show_json).unwrap_or_default();
    let bead = &row["bead"];
    let state = bead["state"].as_str().unwrap_or("?");
    let mut lines: Vec<String> = bd_text.lines().map(str::to_string).collect();
    if let Some(head) = lines.first_mut() {
        if let (Some(dot), true) = (head.rfind(" · "), head.ends_with(']')) {
            head.replace_range(dot + " · ".len().., &format!("{state}]"));
        }
    }
    let field = |k: &str| {
        bead[k]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(|v| format!("  {k}: {v}\n"))
            .unwrap_or_default()
    };
    format!(
        "{}\n\nLIFECYCLE: {state}\n{}{}{}{}{}",
        lines.join("\n"),
        field("holds"),
        field("reason"),
        field("holder"),
        field("tip"),
        row["delivery"]["state"]
            .as_str()
            .map(|d| format!("  delivery: {d}\n"))
            .unwrap_or_default(),
    )
}

/// bd's text, the lifecycle block, then the last red: a failed fact read costs one line, never the show.
fn show_text(
    bd_text: &str,
    row_json: &str,
    facts: Result<Vec<serde_json::Value>, String>,
) -> String {
    let row: serde_json::Value = serde_json::from_str(row_json).unwrap_or_default();
    let shown = with_lifecycle(bd_text, row_json);
    match facts {
        Ok(rows) => with_last_red(&shown, &rows, row["bead"]["tip"].as_str()),
        Err(e) => format!(
            "{shown}LAST RED: cannot tell: {}\n",
            e.split_whitespace().collect::<Vec<_>>().join(" ")
        ),
    }
}

/// `text` with the newest `eject-failure` row (rows come oldest first) under a `LAST RED` heading.
fn with_last_red(text: &str, facts: &[serde_json::Value], tip: Option<&str>) -> String {
    let Some(row) = facts.last() else {
        return text.to_string();
    };
    let field = |k: &str| row.get(k).and_then(|v| v.as_str()).unwrap_or("");
    let digest = field("new_value");
    let mut out = format!(
        "{text}LAST RED ({}, {} by {})\n",
        field("event_type"),
        field("created_at"),
        field("actor")
    );
    let judged = spira_config::ejection::parse(digest).tip;
    if let Some(now) = tip.filter(|now| !judged.is_empty() && *now != judged) {
        out.push_str(&format!(
            "  judged tip {judged}; the bead's tip is now {now}\n"
        ));
    }
    for l in digest.lines() {
        out.push_str(&format!("  {l}\n"));
    }
    out
}

/// The text and writer of a `work note`: `<text> | -  --writer <who>`.
fn note_request(args: &[String]) -> Result<(String, String), (i32, String)> {
    let call = split_reserved(args);
    let [text, flag, writer] = call.args.as_slice() else {
        return Err((REFUSED, "refused: work note: the note names no writer: it is `work <id> note (<text> | -) --writer <who>`; a session's `work note` names itself".into()));
    };
    if flag != drafts::notes::WRITER_FLAG
        || !drafts::notes::is_writer_name(writer)
        || writer == drafts::notes::IMPORTED
    {
        return Err((
            REFUSED,
            format!("refused: work note: {writer:?} is not a writer; name one with --writer <who>"),
        ));
    }
    // `work note -`: the text arrived on the client's stdin, carried as `--stdin` (prose
    // belongs on stdin — law-commit-messages-via-stdin).
    let text = match (text.as_str(), call.stdin) {
        ("-", Some(body)) => body,
        ("-", None) => {
            return Err((
                CANNOT_TELL,
                "work note: `-` given but no text arrived on stdin".into(),
            ))
        }
        _ => text.clone(),
    };
    Ok((text, writer.clone()))
}

fn cmd_note(bead_id: &str, args: &[String]) -> (i32, String) {
    let (text, writer) = match note_request(args) {
        Ok(n) => n,
        Err(refusal) => return refusal,
    };
    let argv = [
        s("note"),
        bead_id.to_string(),
        s("--stdin"),
        s(drafts::notes::WRITER_FLAG),
        writer,
    ];
    match crate::bd::run_stdin(&argv, Some(&text)) {
        Ok(out) => (0, out),
        Err(e) => (CANNOT_TELL, format!("cannot tell: {e}")),
    }
}

fn unanswered_amendment_refusal(bead_id: &str) -> Option<(i32, String)> {
    let mail = spira_config::process::cfg("SPIRA_MAIL")
        .ok()
        .filter(|m| !m.is_empty())?;
    spira_config::amendment::submit_refusal(&mail, bead_id).map(|m| (REFUSED, m))
}

/// `work ack <amend-id> --accept | --decline "<why>"`: the answer is recorded and carried out by `bead.sh amend --ack`.
fn cmd_ack(bead_id: &str, args: &[String]) -> (i32, String) {
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let call = split_reserved(args);
    let a = &call.args;
    let Some(aid) = a
        .first()
        .filter(|x| spira_config::amendment::is_amend_id(x))
    else {
        return (
            CANNOT_TELL,
            "work ack: usage: work ack <amend-id> --accept | --decline \"<why>\"".into(),
        );
    };
    let verdict: Vec<String> = match (a.get(1).map(String::as_str), a.get(2), a.len()) {
        (Some("--accept"), None, 2) => vec![s("--accept")],
        (Some("--decline"), Some(why), 3) if !why.trim().is_empty() => {
            vec![s("--decline"), why.clone()]
        }
        _ => {
            return (
                CANNOT_TELL,
                "work ack: give exactly one of --accept or --decline \"<why>\"".into(),
            )
        }
    };
    let mut argv = vec![s("amend"), bead_id.to_string(), s("--ack"), aid.clone()];
    argv.extend(verdict);
    let (code, out) = crate::bd::tool("bead.sh", &argv, None, &actor, 60);
    if code == 0 {
        (
            0,
            format!(
                "{aid} answered{}",
                if out.trim().is_empty() {
                    String::new()
                } else {
                    format!("\n{out}")
                }
            ),
        )
    } else {
        (code, out)
    }
}

/// The refusals a submit gives before it judges the branch: the row's state, and for the
/// session at its own worktree its rune's exits and an unanswered amendment, then a tip the
/// rounds already ejected.
fn submit_preflight(
    bead_id: &str,
    row: &bead::LifecycleRow,
    tip: &str,
    actor: &str,
    in_session: bool,
) -> Option<(i32, String)> {
    if let Some(refusal) = submit_state_refusal(row, tip) {
        return Some(refusal);
    }
    if in_session {
        if let Some(refusal) = working_exit_refusal("submit", "SUBMITTED", row, actor) {
            return Some(refusal);
        }
        if let Some(refusal) = unanswered_amendment_refusal(bead_id) {
            return Some(refusal);
        }
    }
    if row.ejected_red_tip.as_deref() == Some(tip) {
        let round = ejected_reasons(bead_id, tip);
        let gate = if round.is_none() {
            gate_red_at(bead_id, tip)
        } else {
            None
        };
        return Some((
            REFUSED,
            red_tip_refusal(bead_id, tip, round.as_deref(), gate.as_ref()),
        ));
    }
    None
}

/// A submit's refutation of a send-back of the test code reviewer: `--refutes <test-id>:<question>`
/// with its text as `--stdin`. It is kept for the landing pass beside the item's note and counted
/// once; a submit with none clears one left by an earlier submit.
fn record_refutation(
    run: Option<&std::path::Path>,
    bead_id: &str,
    tip: &str,
    args: &[String],
    note: &dyn Fn(&str) -> Result<(), String>,
    count: &dyn Fn(),
) -> Result<(), (i32, String)> {
    let Some(named) = flag(args, "--refutes") else {
        if let Some(run) = run {
            spira_config::test_review_ledger::spend_refutation(run, bead_id);
        }
        return Ok(());
    };
    let usage = || {
        (
            REFUSED,
            "work submit: --refutes names the send-back as <test-id>:<question 1-3>, with the refutation's text on stdin (`-`)".to_string(),
        )
    };
    let (test_id, question) = named.rsplit_once(':').ok_or_else(usage)?;
    let question: u8 = question
        .parse()
        .ok()
        .filter(|q| (1..=3).contains(q))
        .ok_or_else(usage)?;
    let text = flag(args, "--stdin")
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty() && !test_id.is_empty())
        .ok_or_else(usage)?;
    let run = run.ok_or((
        CANNOT_TELL,
        "cannot tell: SPIRA_RUN is not set, so the refutation has nowhere to be kept".to_string(),
    ))?;
    spira_config::test_review_ledger::put_refutation(
        run,
        &spira_config::test_review_ledger::Refutation {
            bead: bead_id.to_string(),
            test_id: test_id.to_string(),
            question,
            text: text.clone(),
            tip: tip.to_string(),
            at: crate::db::now_epoch() as u64,
        },
    )
    .map_err(|e| (CANNOT_TELL, format!("cannot tell: {e}")))?;
    note(&format!(
        "Refutation of the test code reviewer's send-back on {test_id} question {question}, at {tip}:\n{text}"
    ))
    .map_err(|e| (CANNOT_TELL, format!("cannot tell: {e}")))?;
    count();
    Ok(())
}

fn cmd_submit(bead_id: &str, args: &[String]) -> (i32, String) {
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let Some(tip) = flag(args, "--tip") else {
        return (CANNOT_TELL, "work submit: --tip is required (the client reads it from the worktree; the verb itself never takes one)".into());
    };
    let row = match crate::plane::bead(bead_id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (
                CANNOT_TELL,
                format!("work submit: no bead row for {bead_id}"),
            )
        }
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e:?}")),
    };
    if let Some(done) = submit_steps::already_submitted(&crate::plane::call, &row, &tip) {
        return done.work_answer();
    }
    if let Some(refusal) = submit_preflight(bead_id, &row, &tip, &actor, true) {
        return refusal;
    }
    // The hold is on the row before the tip is, so no lander sees the tip without it.
    if let Err(e) = crate::issue_match::bind(&mut crate::issue_match::Live, bead_id) {
        return (CANNOT_TELL, format!("cannot tell: work submit: whether {bead_id} names images of its issue: {e}; nothing was submitted"));
    }
    let run = spira_config::process::cfg("SPIRA_RUN")
        .ok()
        .filter(|r| !r.is_empty())
        .map(std::path::PathBuf::from);
    if let Err(refusal) = record_refutation(
        run.as_deref(),
        bead_id,
        &tip,
        args,
        &|text| crate::bd::note(bead_id, text).map(|_| ()),
        &|| crate::bd::record_event("test_review_refutations", "submit"),
    ) {
        return refusal;
    }
    let gates =
        |prep: &submit_steps::Preparation| -> Result<Vec<submit_steps::Evidence>, (i32, String)> {
            let mut evidence = Vec::new();
            let mut passed = |check: &str, summary: String, output_ref: Option<String>| {
                evidence.push(submit_steps::Evidence {
                    check: check.to_string(),
                    tree: prep.tree.clone(),
                    exit: 0,
                    summary,
                    output_ref,
                })
            };
            if let Some(refusal) = lint_refusal(bead_id, &tip, &actor) {
                return Err(refusal);
            }
            passed("lint", "compile-and-lint passed".into(), None);
            if let Some(run) = &run {
                let repo = submit_repo(bead_id)?;
                let checkout = repo_checkout(&repo);
                if let Some((root, landref)) = &checkout {
                    let record = |cause: &str| {
                        crate::facts::append(&[crate::facts::fact_of(
                            bead_id,
                            spira_config::fact_kind::SUITE_DROPPED,
                            cause,
                            &actor,
                            crate::db::now_epoch(),
                        )])
                    };
                    if let Err(e) = spira_config::proof::drop_deleted_suites(
                        run, bead_id, root, landref, &record,
                    ) {
                        return Err((CANNOT_TELL, format!("cannot tell: {e}")));
                    }
                }
                let runner = |check: &str, secs: u64| {
                    let Some((program, args)) = check_invocation(
                        check,
                        &tip,
                        &repo,
                        checkout.as_ref().map(|(r, l)| (r.as_str(), l.as_str())),
                    ) else {
                        return (CANNOT_TELL, format!("{check} is a fence and {repo} names no checkout or landing ref to run it in"));
                    };
                    // batch-job: one check by its own runner, bounded by what is left of the submit's budget
                    crate::bd::tool(program, &args, None, &actor, secs)
                };
                let owed = owed_tiers(&tip, &repo, &actor)?;
                if let Some(refusal) =
                    proof_refusal(run, bead_id, &tip, &owed, PROOF_BUDGET_SECS, &runner)
                {
                    return Err(refusal);
                }
                let mut ran = spira_config::proof::failing(run, bead_id);
                ran.extend(owed);
                ran.sort();
                ran.dedup();
                for check in ran.iter().filter(|c| !left_to_round(c)) {
                    let summary = spira_config::proof::recorded_summary(run, bead_id, &tip, check)
                        .unwrap_or_default();
                    let output = spira_config::proof::run_output_path(run, bead_id, &tip, check)
                        .ok()
                        .map(|p| p.display().to_string());
                    passed(check, summary, output);
                }
            }
            record_target_verdict(bead_id, "submit", args)?;
            record_unit_red_on_base(bead_id, args)?;
            Ok(evidence)
        };
    let build_dir = flag(args, "--build-dir").filter(|d| !d.is_empty());
    let repo = submit_repo(bead_id).ok();
    let checkout = repo.as_deref().and_then(live_checkout);
    let (done, stack) = submit_tip(
        SubmitPorts {
            checkout,
            read: &|id| crate::plane::bead(id).map_err(|e| format!("{e:?}")),
            in_flight: &|id| repo.as_deref().is_some_and(|r| sibling_in_flight(id, r)),
            known: &mut |ids| crate::callers::Bd::known(&mut crate::bd::LiveBd, ids),
            call: &crate::plane::call,
        },
        bead_id,
        &tip,
        &actor,
        gates,
    );
    if done.0 != 0 {
        if let Some(run) = &run {
            spira_config::test_review_ledger::spend_refutation(run, bead_id);
        }
    }
    let done = with_pair_advice(done, || {
        submit_pair_advice(bead_id, &tip, &stack.keys().cloned().collect::<Vec<_>>())
    });
    if let (0, Some(dir)) = (done.0, build_dir) {
        let fact = crate::facts::build_dir(bead_id, &tip, &dir, &actor, crate::db::now_epoch());
        if let Err(e) = crate::facts::append(&[fact]) {
            return (done.0, format!("{}\nwork submit: the build directory was not recorded ({e}); the gate builds cold", done.1));
        }
    }
    let done = with_match_pass(done, || {
        crate::issue_match::file_owed(&mut crate::issue_match::Live, bead_id)
    });
    if let (0, Some(run)) = (done.0, &run) {
        if !spira_config::proof::failing(run, bead_id)
            .iter()
            .any(|c| left_to_round(c))
        {
            spira_config::proof::clear_failing(run, bead_id);
        }
    }
    done
}

/// The checkout, ports and answer a submit step of the verbs runs against: the live ones.
fn live_ports(
    bead_id: &str,
) -> Result<(Option<SubmitCheckout>, Option<String>), submit_steps::Outcome> {
    let repo = submit_repo(bead_id).map_err(submit_steps::Outcome::of_refusal)?;
    Ok((live_checkout(&repo), Some(repo)))
}

/// `submit-prepare <id> --tip T --actor A`: the preparation, or the outcome that ends the submit.
pub(crate) fn submit_prepare_verb(args: &[String]) -> (i32, String) {
    let (Some(id), Some(tip), Some(actor)) =
        (args.first(), flag(args, "--tip"), flag(args, "--actor"))
    else {
        return (
            CANNOT_TELL,
            "submit-prepare: <id>, --tip and --actor are required".into(),
        );
    };
    match crate::plane::bead(id) {
        Ok(Some(row)) => {
            if let Some(refusal) = submit_preflight(id, &row, &tip, &actor, false) {
                return submit_steps::Outcome::of_refusal(refusal).verb_answer();
            }
        }
        Ok(None) => return (CANNOT_TELL, format!("submit-prepare: no bead row for {id}")),
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e:?}")),
    }
    if let Err(e) = crate::issue_match::bind_or_hold(&mut crate::issue_match::Live, id) {
        return (CANNOT_TELL, format!("cannot tell: submit-prepare: {e}"));
    }
    let (checkout, repo) = match live_ports(id) {
        Ok(p) => p,
        Err(out) => return out.verb_answer(),
    };
    if checkout.is_none() {
        return submit_steps::Outcome::unavailable(
            "cannot tell: this repository names no checkout or landing ref to prepare against",
        )
        .verb_answer();
    }
    let mut ports = SubmitPorts {
        checkout,
        read: &|id| crate::plane::bead(id).map_err(|e| format!("{e:?}")),
        in_flight: &|b| repo.as_deref().is_some_and(|r| sibling_in_flight(b, r)),
        known: &mut |ids| crate::callers::Bd::known(&mut crate::bd::LiveBd, ids),
        call: &crate::plane::call,
    };
    match submit_steps::prepare(&mut ports, id, &tip) {
        Ok(p) => (
            0,
            serde_json::json!({"outcome": "ready", "preparation": p}).to_string(),
        ),
        Err(out) => out.verb_answer(),
    }
}

/// What `submit-apply` reads on stdin.
#[derive(serde::Deserialize)]
struct ApplyInput {
    preparation: submit_steps::Preparation,
    #[serde(default)]
    evidence: Vec<submit_steps::Evidence>,
}

/// `submit-apply <id> --attempt ID --actor A [--end-on-reject] --json <input>`.
pub(crate) fn submit_apply_verb(args: &[String]) -> (i32, String) {
    let (Some(id), Some(attempt), Some(actor), Some(body)) = (
        args.first(),
        flag(args, "--attempt"),
        flag(args, "--actor"),
        flag(args, "--json"),
    ) else {
        return (
            CANNOT_TELL,
            "submit-apply: <id>, --attempt and --actor are required, with the preparation and evidence as JSON on stdin".into(),
        );
    };
    let input: ApplyInput = match serde_json::from_str(&body) {
        Ok(i) => i,
        Err(e) => {
            return (
                CANNOT_TELL,
                format!("submit-apply: the preparation and evidence on stdin did not parse: {e}"),
            )
        }
    };
    if input.preparation.bead_id != *id {
        return (
            CANNOT_TELL,
            format!(
                "submit-apply: the preparation is for {}, not {id}",
                input.preparation.bead_id
            ),
        );
    }
    let (checkout, _) = match live_ports(id) {
        Ok(p) => p,
        Err(out) => return out.verb_answer(),
    };
    let ask = submit_steps::ApplyAsk {
        attempt: &attempt,
        actor: &actor,
        end_on_reject: args.iter().any(|a| a == "--end-on-reject"),
    };
    let done = submit_steps::apply(
        checkout.as_ref(),
        &crate::plane::call,
        &input.preparation,
        &input.evidence,
        &ask,
    )
    .verb_answer();
    // The answer is JSON the caller parses, so a pass not filed is said on stderr alone.
    if done.0 == 0 {
        if let Err(e) = crate::issue_match::file_owed(&mut crate::issue_match::Live, id) {
            eprintln!("submit-apply: {id} is held for its issue's images and its match pass is not filed: {e}");
        }
    }
    done
}

/// A successful submit's answer, naming the match pass it filed. A pass that could not be filed
/// leaves the tip held, which the sweep reports at the hold's deadline.
fn with_match_pass(
    done: (i32, String),
    file: impl FnOnce() -> Result<Option<String>, String>,
) -> (i32, String) {
    if done.0 != 0 {
        return done;
    }
    match file() {
        Ok(None) => done,
        Ok(Some(pass)) => (
            0,
            format!(
                "{}\nheld for its issue's images: {pass} compares this tip with them",
                done.1
            ),
        ),
        Err(e) => (
            0,
            format!(
                "{}\nheld for its issue's images; the match pass is not filed yet: {e}",
                done.1
            ),
        ),
    }
}

/// A successful submit's answer with its advice appended; the exit code is the submit's own.
fn with_pair_advice(done: (i32, String), advice: impl FnOnce() -> String) -> (i32, String) {
    if done.0 != 0 {
        return done;
    }
    (done.0, format!("{}\n{}", done.1, advice()))
}

const WAITING_STATES: &str = "SUBMITTED,CERTIFIED,IN_DELIVERY";

/// The pair advice for a submitted tip against the repository's other waiting rows; a report that
/// cannot be computed says so.
fn submit_pair_advice(bead_id: &str, tip: &str, stack: &[String]) -> String {
    let repo = match submit_repo(bead_id) {
        Ok(r) => r,
        Err((_, e)) => return format!("pair advice unavailable: {e}"),
    };
    let Some((root, landref)) = landing_checkout(&repo) else {
        return format!("pair advice unavailable: {repo} names no checkout or landing ref");
    };
    let base_fq = Some(spira_config::repos::qualify_base_ref(&landref, &root))
        .filter(|b| !b.is_empty())
        .unwrap_or(landref);
    let git = |a: &[&str]| crate::git_evidence::git_code_output(std::path::Path::new(&root), a);
    waiting_pair_advice(
        &crate::plane::read,
        &git,
        &repo,
        &base_fq,
        tip,
        bead_id,
        stack,
    )
}

fn waiting_pair_advice(
    read: &dyn Fn(&[String]) -> (i32, String),
    git: &dyn Fn(&[&str]) -> (i32, String),
    repo: &str,
    base_fq: &str,
    tip: &str,
    bead_id: &str,
    stack: &[String],
) -> String {
    match spira_lc::list_pages(&["--state", WAITING_STATES, "--repo", repo], |a| read(a)) {
        Ok(rows) => pair_advice(git, &rows, base_fq, tip, bead_id, stack),
        Err(e) => format!("pair advice unavailable: {e}"),
    }
}

/// What the waiting items of the repository make of `tip`: advice, never a refusal.
fn pair_advice(
    git: &dyn Fn(&[&str]) -> (i32, String),
    rows: &[serde_json::Value],
    base_fq: &str,
    tip: &str,
    own_id: &str,
    stack: &[String],
) -> String {
    use spira_config::rebase_check::Pair;
    const HEADING: &str = "advice, not a refusal: the round resolves a mechanical conflict; read a named branch only if your own change must account for it";
    let waiting = ["SUBMITTED", "CERTIFIED", "IN_DELIVERY"];
    let others: Vec<(&str, &str, &str)> = rows
        .iter()
        .filter_map(|r| {
            Some((
                r["bead_id"].as_str()?,
                r["state"].as_str()?,
                r["tip"].as_str().filter(|t| !t.is_empty())?,
            ))
        })
        .filter(|(id, state, _)| {
            *id != own_id && !stack.iter().any(|s| s == id) && waiting.contains(state)
        })
        .collect();
    let lines: Vec<String> = others
        .iter()
        .filter_map(|(id, state, other)| {
            match spira_config::rebase_check::pair(git, base_fq, tip, other) {
                Pair::Conflict { paths } => Some(format!(
                    "  {id} ({state}) conflicts in: {}",
                    paths.join(", ")
                )),
                Pair::Contains { outer, .. } if outer == tip => {
                    Some(format!("  this branch contains {id} ({state})"))
                }
                Pair::Contains { .. } => Some(format!("  {id} ({state}) contains this branch")),
                Pair::Unknown(e) => Some(format!("  {id} ({state}) could not be compared: {e}")),
                Pair::Merge | Pair::Disjoint => None,
            }
        })
        .collect();
    if lines.is_empty() {
        return format!(
            "{HEADING}\nno waiting item's branch conflicts with this one ({} compared)",
            others.len()
        );
    }
    format!("{HEADING}\n{}", lines.join("\n"))
}

/// Full-workspace checks the landing round runs on every member anyway. An in-band run outlasts
/// any RPC deadline and builds inside the broker's process tree, so submit leaves these to the
/// round: a red there ejects the bead again with the failing line.
fn left_to_round(check: &str) -> bool {
    check == "unit-tests" || spira_config::round_step::proven_by_round(check)
}

/// The runner that owns a named check: the round's lint and build steps are the repository's
/// compile-and-lint tier, a `fence-<name>` is one fence of the tip's `gate.steps`, anything else
/// is a testenv suite. `None` when a fence has no checkout to run in.
fn check_invocation(
    check: &str,
    tip: &str,
    repo: &str,
    checkout: Option<(&str, &str)>,
) -> Option<(&'static str, Vec<String>)> {
    let s = |v: &[&str]| v.iter().map(|a| a.to_string()).collect::<Vec<_>>();
    if matches!(check, "spira-lint" | "workspace-build") {
        return Some(("testenv", s(&["lint", tip, repo])));
    }
    if let Some(fence) = check.strip_prefix("fence-") {
        let (root, base) = checkout?;
        return Some((
            "gate",
            s(&[
                "fence-run",
                fence,
                "--repo",
                root,
                "--tip",
                tip,
                "--base",
                base,
            ]),
        ));
    }
    Some(("testenv", s(&["--suites", check, tip, repo])))
}

/// The repository's checkout and landing ref.
fn repo_checkout(repo: &str) -> Option<(String, String)> {
    let root = crate::repo_config::registered_root(repo)
        .ok()?
        .display()
        .to_string();
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let reg = spira_config::repos::Registry::from_env(env, std::path::Path::new(&home));
    let landref = spira_config::repos::landref(&reg, &root)?;
    Some((root, landref))
}

/// What `work submit` may spend running the checks an ejection named; a retry resumes, because
/// every pass is recorded as it happens.
const PROOF_BUDGET_SECS: u64 = 270;

/// A bead whose ejection named failing checks is submitted only when each has a passing run
/// recorded at `tip`. The broker runs the missing ones itself (the dwarf has no testenv), records
/// the exit code and the check's own summary line, and refuses naming whatever is still unproven.
fn proof_refusal(
    run: &std::path::Path,
    bead_id: &str,
    tip: &str,
    owed: &[String],
    budget: u64,
    runner: &dyn Fn(&str, u64) -> (i32, String),
) -> Option<(i32, String)> {
    use spira_config::proof;
    let unproven = || {
        let mut all = proof::failing(run, bead_id);
        for o in owed {
            if !all.contains(o) {
                all.push(o.clone());
            }
        }
        all.retain(|c| !left_to_round(c) && !proof::proven(run, bead_id, tip, c));
        all
    };
    let missing = unproven();
    if missing.is_empty() {
        return None;
    }
    let started = std::time::Instant::now();
    let mut notes = Vec::new();
    for check in &missing {
        let left = budget.saturating_sub(started.elapsed().as_secs());
        if left == 0 {
            break;
        }
        let (rc, out) = runner(check, left);
        match rc {
            0 | 1 => {
                if let Err(e) = proof::record_run(run, bead_id, tip, check, rc, &out) {
                    return Some((
                        CANNOT_TELL,
                        format!("cannot tell: the run of {check} could not be recorded: {e}"),
                    ));
                }
                if rc == 1 {
                    notes.push(format!(
                        "{check} FAILED at {tip}: {}",
                        out.lines()
                            .rev()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .unwrap_or("no output")
                    ));
                }
            }
            _ => notes.push(format!(
                "{check} could not run (rc={rc}): {}",
                out.trim_end()
            )),
        }
    }
    let still = unproven();
    if still.is_empty() {
        return None;
    }
    let ejected = proof::failing(run, bead_id);
    let mut msg = format!(
        "refused: no passing run is recorded at {tip} for: {}.",
        still.join(", ")
    );
    if !ejected.is_empty() {
        msg.push_str(&format!(
            " {bead_id} was ejected for failing {}.",
            ejected.join(", ")
        ));
    }
    if !owed.is_empty() {
        msg.push_str(&format!(
            " The diff obliges its repository's own CI tiers: {}.",
            owed.join(", ")
        ));
    }
    for n in notes {
        msg.push_str(&format!("\n  {n}"));
    }
    msg.push_str(&format!("\nFix the failure, commit, and run `work submit` again — it runs each unproven check with the runner that owns it (a suite by testenv, a fence by gate fence-run, lint by testenv lint) at {tip}."));
    Some((REFUSED, msg))
}

/// The tiers its repository's own declaration says this tip's diff obliges it to have passed;
/// the repository decides, so a harness bead or a repository declaring none owes nothing.
fn owed_tiers(tip: &str, repo: &str, actor: &str) -> Result<Vec<String>, (i32, String)> {
    let args = ["owed".to_string(), tip.to_string(), repo.to_string()];
    // batch-job: one git diff and one git show
    match crate::bd::tool("testenv", &args, None, actor, 60) {
        (0, out) => Ok(out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect()),
        (_, out) => Err((
            CANNOT_TELL,
            format!(
                "cannot tell: the CI tiers this diff obliges could not be determined: {}",
                out.trim_end()
            ),
        )),
    }
}

fn submit_repo(bead_id: &str) -> Result<String, (i32, String)> {
    match crate::plane::repo(bead_id) {
        Ok(Some(r)) => Ok(r),
        Ok(None) => match crate::bd::repo_label(bead_id) {
            Ok(Some(r)) => Ok(r),
            Ok(None) => Err((CANNOT_TELL, format!("cannot tell: {bead_id} names no repository (no bead.repo, no repo: label)"))),
            Err(e) => Err((CANNOT_TELL, format!("cannot tell: {bead_id}'s row names no repository and its label could not be read: {e}"))),
        },
        Err(e) => Err((CANNOT_TELL, format!("cannot tell: {e:?}"))),
    }
}

/// The repository root and landing ref the submit's branch rules read; `None` when the registry
/// names no checkout for the repository (a world or fixture with no content behind it).
fn landing_checkout(repo: &str) -> Option<(String, String)> {
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let reg = spira_config::repos::Registry::from_env(env, std::path::Path::new(&home));
    let root = reg.root(repo)?;
    let landref = spira_config::repos::landref(&reg, &root)?;
    Some((root, landref))
}

/// Git in one checkout: arguments in, exit code and stdout out.
type Git = dyn Fn(&[&str]) -> (i32, String);
type Fetch = dyn Fn(&str, &str) -> (i32, String);

/// The repository a submit's branch rules read: its landing ref and its git.
struct SubmitCheckout {
    landref: String,
    base_fq: String,
    remote: Option<String>,
    prefix: Result<String, String>,
    git: Box<Git>,
    fetch: Box<Fetch>,
}

fn live_checkout(repo: &str) -> Option<SubmitCheckout> {
    let (root, landref) = landing_checkout(repo)?;
    let base_fq = Some(spira_config::repos::qualify_base_ref(&landref, &root))
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| landref.clone());
    let remote = spira_config::repos::ref_remote(&landref, Some(&root));
    let (git_root, fetch_root) = (
        std::path::PathBuf::from(&root),
        std::path::PathBuf::from(&root),
    );
    Some(SubmitCheckout {
        landref,
        base_fq,
        remote,
        prefix: spira_config::process::cfg("SPIRA_ID_PREFIX"),
        git: Box::new(move |a| crate::git_evidence::git_code_output(&git_root, a)),
        fetch: Box::new(move |remote, branch| fetch_landing_ref(&fetch_root, remote, branch)),
    })
}

/// What a submit reads and writes beyond its row and tip.
struct SubmitPorts<'a> {
    checkout: Option<SubmitCheckout>,
    read: &'a dyn Fn(&str) -> Result<Option<bead::LifecycleRow>, String>,
    in_flight: &'a dyn Fn(&str) -> bool,
    known: &'a mut spira_config::cite::Lookup<'a>,
    call: &'a dyn Fn(&[String]) -> (i32, String),
}

/// Prepares `tip`, runs `gates` once for the evidence, then applies it under a fresh attempt. A
/// landing base that advanced meanwhile discards the preparation, which is judged again once
/// against the new base; the evidence, bound to the same tree, is applied as it is. The answer is
/// paired with the stack the submit kept.
fn submit_tip(
    mut ports: SubmitPorts<'_>,
    bead_id: &str,
    tip: &str,
    actor: &str,
    gates: impl FnOnce(&submit_steps::Preparation) -> Result<Vec<submit_steps::Evidence>, (i32, String)>,
) -> ((i32, String), bead::Stack) {
    let none = bead::Stack::new();
    let mut prep = match submit_steps::prepare(&mut ports, bead_id, tip) {
        Ok(p) => p,
        Err(out) => return (out.work_answer(), none),
    };
    let evidence = match gates(&prep) {
        Ok(e) => e,
        Err(refusal) => return (refusal, none),
    };
    let call = ports.call;
    let apply = |checkout: Option<&SubmitCheckout>, prep: &submit_steps::Preparation| {
        let attempt = crate::control::served::request_id();
        let ask = submit_steps::ApplyAsk {
            attempt: &attempt,
            actor,
            end_on_reject: false,
        };
        submit_steps::apply(checkout, call, prep, &evidence, &ask)
    };
    let mut out = apply(ports.checkout.as_ref(), &prep);
    if matches!(&out, submit_steps::Outcome::Invalidated { moved, .. } if moved == "base") {
        prep = match submit_steps::prepare(&mut ports, bead_id, tip) {
            Ok(p) => p,
            Err(refused) => return (refused.work_answer(), none),
        };
        out = apply(ports.checkout.as_ref(), &prep);
    }
    (out.work_answer(), prep.observed.stack())
}

/// The row with only the recorded prerequisites whose tip `tip` holds, and the depth of what is
/// left: a branch that does not carry a prerequisite is not stacked on it, nor on a LANDED one
/// once it holds `landref`. An ancestry that
/// cannot be read drops nothing and answers cannot tell. Only a WORKING row is narrowed: a
/// waiting row whose submit then failed would keep its old tip with the prerequisite unnamed.
fn held_stack(
    row: &bead::LifecycleRow,
    tip: &str,
    git: Option<&Git>,
    landref: &str,
    read: &dyn Fn(&str) -> Result<Option<bead::LifecycleRow>, String>,
) -> Result<bead::LifecycleRow, (i32, String)> {
    let mut held = row.clone();
    if row.state != bead::BeadState::Working || row.stack.is_empty() {
        return Ok(held);
    }
    let cannot = |why: String| {
        (
            CANNOT_TELL,
            format!(
                "cannot tell: whether {tip} holds the stack {} recorded: {why}",
                row.bead_id
            ),
        )
    };
    let git =
        git.ok_or_else(|| cannot("its repository names no checkout or landing ref".into()))?;
    for (id, recorded) in &row.stack {
        match git(&["merge-base", "--is-ancestor", recorded, tip]) {
            (0, _) => {}
            (1, _) => {
                held.stack.remove(id);
            }
            (code, out) => {
                return Err(cannot(format!(
                    "git merge-base --is-ancestor {recorded} exited {code}: {}",
                    out.trim_end()
                )))
            }
        }
    }
    let mut landed = Vec::new();
    for id in held.stack.keys() {
        match read(id) {
            Ok(Some(p)) if p.state == bead::BeadState::Landed => landed.push(id.clone()),
            Ok(_) => {}
            Err(e) => return Err(cannot(e)),
        }
    }
    if !landed.is_empty() {
        match git(&["merge-base", "--is-ancestor", landref, tip]) {
            (0, _) => {
                for id in &landed {
                    held.stack.remove(id);
                }
            }
            (1, _) => {}
            (code, out) => {
                return Err(cannot(format!(
                    "git merge-base --is-ancestor {landref} exited {code}: {}",
                    out.trim_end()
                )))
            }
        }
    }
    if held.stack.len() < row.stack.len() {
        // A prerequisite with no row counts as unstacked here; `stack_evidence` refuses it.
        let depths = held
            .stack
            .keys()
            .map(|id| read(id).map(|p| p.map_or(0, |p| p.stack_depth)))
            .collect::<Result<Vec<_>, _>>()
            .map_err(cannot)?;
        held.stack_depth = depth_over(depths);
    }
    Ok(held)
}

/// The recorded stack a branch is judged against: the prerequisites' ids and fixed tips, and how
/// to read a sibling's row.
pub(crate) struct BranchStack<'a> {
    pub(crate) ids: &'a [String],
    pub(crate) tips: &'a [String],
    pub(crate) read: &'a dyn Fn(&str) -> Result<Option<bead::LifecycleRow>, String>,
}

/// A commit naming an in-flight sibling that is still waiting (not landed) rides under this bead's
/// only when the recorded stack names that sibling; the refusal records nothing.
fn unstacked_sibling_refusal(
    commits: &[Commit],
    bead_id: &str,
    stack: &BranchStack<'_>,
    in_flight: &dyn Fn(&str) -> bool,
) -> Option<(i32, String)> {
    use bead::BeadState::{Certified, InDelivery, Submitted};
    let mut siblings: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (sha, subject, message) in commits {
        if crate::git_evidence::message_names_bead(message, bead_id) {
            continue;
        }
        for id in named_beads(message, bead_id) {
            if id != bead_id && !stack.ids.contains(&id) && in_flight(&id) {
                let line = format!("  {} {subject}", &sha[..sha.len().min(12)]);
                siblings.entry(id).or_default().push(line);
            }
        }
    }
    let mut refused: Vec<(String, &str, Vec<String>)> = Vec::new();
    for (id, lines) in siblings {
        match (stack.read)(&id) {
            Ok(Some(row)) if matches!(row.state, Submitted | Certified | InDelivery) => {
                refused.push((id, row.state.as_str(), lines));
            }
            Ok(_) => {}
            Err(e) => {
                return Some((
                    CANNOT_TELL,
                    format!("cannot tell: the state of {id} could not be read: {e}"),
                ))
            }
        }
    }
    if refused.is_empty() {
        return None;
    }
    let listing: Vec<String> = refused
        .iter()
        .map(|(id, state, lines)| format!("{id} ({state}), in commits:\n{}", lines.join("\n")))
        .collect();
    let exits: Vec<String> = refused
        .iter()
        .map(|(id, ..)| format!("`work stack-on {id}`"))
        .collect();
    Some((
        REFUSED,
        format!(
            "refused: this branch carries commits of unlanded siblings, and {bead_id}'s stack does not name them:\n{}\nRecord the stack with {}, or rebase the branch off those commits, then run `work submit` again",
            listing.join("\n"),
            exits.join(" and ")
        ),
    ))
}

/// The branch rules of a submit, read against that checkout.
fn branch_refusal(
    checkout: &SubmitCheckout,
    bead_id: &str,
    tip: &str,
    stack: &BranchStack<'_>,
    in_flight: &dyn Fn(&str) -> bool,
    known: &mut spira_config::cite::Lookup<'_>,
) -> Option<(i32, String)> {
    let stack_tips = stack.tips;
    let git = checkout.git.as_ref();
    let landref = checkout.landref.as_str();
    let (fork, commits) = match branch_evidence(git, landref, tip, stack_tips) {
        Ok(read) => read,
        Err(why) => return Some((CANNOT_TELL, format!("cannot tell: {why}"))),
    };
    if let Some(m) = finishing_refusal(landref, tip, bead_id, fork.as_deref(), &commits, in_flight)
    {
        return Some((REFUSED, m));
    }
    if let Some(refusal) = unstacked_sibling_refusal(&commits, bead_id, stack, in_flight) {
        return Some(refusal);
    }
    let prefix = match &checkout.prefix {
        Ok(p) => p,
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    };
    let pairs: Vec<(String, String)> = commits
        .iter()
        .map(|(sha, _, msg)| (sha.clone(), msg.clone()))
        .collect();
    if let Some(r) = phantom_refusal(&pairs, prefix, known) {
        return Some(r);
    }
    if !stack_tips.is_empty() {
        return None;
    }
    merge_refusal(
        git,
        checkout.fetch.as_ref(),
        checkout.remote.as_deref(),
        prefix,
        landref,
        &checkout.base_fq,
        tip,
    )
}

fn fetch_landing_ref(root: &std::path::Path, remote: &str, branch: &str) -> (i32, String) {
    let secs = spira_config::repo_admin::FORGE_FETCH_SECS.to_string();
    let run = state_store::phases::child("git", || {
        crate::proc::bounded_for("git", &secs)
            .map_err(std::io::Error::other)?
            .arg("-C")
            .arg(root)
            .args(["fetch", "-q", "--no-write-fetch-head", remote, branch])
            .output()
    });
    match run {
        Ok(out) if out.status.success() => (0, String::new()),
        Ok(out) => (
            out.status.code().unwrap_or(1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ),
        Err(e) => (1, e.to_string()),
    }
}

/// A tip with a content conflict against the landing ref stays WORKING, so the session that wrote
/// it resolves the conflict; the exit check asks the same function. A remote landing ref is
/// fetched first so the trial reads the ref as it stands now; a fetch that fails cannot tell.
#[allow(clippy::too_many_arguments)]
fn merge_refusal(
    git: &dyn Fn(&[&str]) -> (i32, String),
    fetch: &dyn Fn(&str, &str) -> (i32, String),
    remote: Option<&str>,
    prefix: &str,
    landref: &str,
    base_fq: &str,
    tip: &str,
) -> Option<(i32, String)> {
    if let Some(remote) = remote {
        let branch = spira_config::repos::ref_branch(landref);
        let (code, err) = fetch(remote, &branch);
        if code != 0 {
            return Some((
                CANNOT_TELL,
                format!(
                    "cannot tell: could not fetch {remote} {branch} before the merge check: {}",
                    err.trim()
                ),
            ));
        }
    }
    match spira_config::rebase_check::merge_onto(git, base_fq, tip) {
        spira_config::rebase_check::Merge::Clean => None,
        spira_config::rebase_check::Merge::Conflict { paths, .. } => {
            let named = if paths.is_empty() {
                "unknown".to_string()
            } else {
                paths.join(", ")
            };
            let landed = landed_beads(git, prefix, base_fq, tip, &paths);
            Some((
                REFUSED,
                format!("refused: {tip} does not merge onto the landing ref {landref} — conflicts in: {named}; landed since your branch forked: {landed}. Rebase (or merge) onto {landref}, resolve, re-run your item's tests (`work test`, `work checks`), commit, and run `work submit` again"),
            ))
        }
        spira_config::rebase_check::Merge::Unknown(out) => Some((
            CANNOT_TELL,
            format!(
                "cannot tell: git merge-tree of {tip} onto {base_fq} failed: {}",
                out.trim()
            ),
        )),
    }
}

/// Bead ids cited by landing-ref commits, not on the tip, that touch a conflicting path.
fn landed_beads(
    git: &dyn Fn(&[&str]) -> (i32, String),
    prefix: &str,
    base_fq: &str,
    tip: &str,
    paths: &[String],
) -> String {
    if paths.is_empty() {
        return "unknown".to_string();
    }
    let range = format!("{tip}..{base_fq}");
    let mut args = vec!["log", "--format=%H%x09%s", range.as_str(), "--"];
    args.extend(paths.iter().map(String::as_str));
    let (code, out) = git(&args);
    if code != 0 {
        return "unknown".to_string();
    }
    let ids: std::collections::BTreeSet<String> = out
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .flat_map(|(_, subject)| spira_config::cite::citations(subject, prefix))
        .collect();
    if ids.is_empty() {
        "unknown".to_string()
    } else {
        ids.into_iter().collect::<Vec<_>>().join(", ")
    }
}

/// A commit citing a bead id the store does not hold refuses; a store that cannot answer is
/// `CANNOT_TELL`, never a pass.
pub(crate) fn phantom_refusal(
    commits: &[(String, String)],
    prefix: &str,
    known: &mut spira_config::cite::Lookup<'_>,
) -> Option<(i32, String)> {
    match spira_config::cite::phantoms(commits, prefix, known) {
        Ok(p) if p.is_empty() => None,
        Ok(p) => Some((REFUSED, spira_config::cite::refusal(&p))),
        Err(e) => Some((
            CANNOT_TELL,
            format!("cannot tell: the bead store did not answer the citation check: {e}"),
        )),
    }
}

/// A sibling's commits may ride under this bead's (law-a-rebase-loop-is-sequenced-not-split): the
/// sibling is in flight — submitted, certified, in a round, or landed — in the same repository.
fn sibling_in_flight(id: &str, repo: &str) -> bool {
    row_in_flight(
        crate::plane::repo(id).ok().flatten().as_deref(),
        crate::plane::bead(id).ok().flatten().as_ref(),
        repo,
    )
}

fn row_in_flight(row_repo: Option<&str>, row: Option<&bead::LifecycleRow>, repo: &str) -> bool {
    row_repo == Some(repo) && row.is_some_and(|r| state_in_flight(r.state))
}

fn state_in_flight(state: bead::BeadState) -> bool {
    use bead::BeadState::{Certified, InDelivery, Landed, Submitted};
    matches!(state, Submitted | Certified | InDelivery | Landed)
}

/// A commit's sha, subject and full message.
type Commit = (String, String, String);

/// The git reads behind `finishing_refusal`: the fork with the landing ref and the commits above it.
fn branch_evidence(
    git: &dyn Fn(&[&str]) -> (i32, String),
    landref: &str,
    tip: &str,
    stack_tips: &[String],
) -> Result<(Option<String>, Vec<Commit>), String> {
    let failed = |args: &[&str], code: i32, out: &str| {
        format!("git {} exited {code}: {}", args.join(" "), out.trim_end())
    };
    // Exit 1 with nothing said is git's answer for unrelated histories; anything else failed.
    let merge_base = ["merge-base", landref, tip];
    let fork = match git(&merge_base) {
        (0, f) => Some(f.trim().to_string()),
        (1, out) if out.trim().is_empty() => None,
        (code, out) => return Err(failed(&merge_base, code, &out)),
    };
    let excluded: Vec<String> = std::iter::once(landref)
        .chain(stack_tips.iter().map(String::as_str))
        .map(|t| format!("^{t}"))
        .collect();
    let mut args = vec!["log", "--no-merges", "--format=%H%x1f%s%x1f%B%x1e", tip];
    args.extend(excluded.iter().map(String::as_str));
    let out = match git(&args) {
        (0, out) => out,
        (code, out) => {
            return Err(failed(&["log", tip, &format!("^{landref}")], code, &out));
        }
    };
    let commits = out
        .split('\x1e')
        .map(|rec| rec.trim_start_matches('\n'))
        .filter(|rec| !rec.is_empty())
        .map(|rec| {
            // A record cut short keeps empty fields, so it names nothing and refuses.
            let mut f = rec.splitn(3, '\x1f').map(str::to_string);
            (
                f.next().unwrap_or_default(),
                f.next().unwrap_or_default(),
                f.next().unwrap_or_default(),
            )
        })
        .collect();
    Ok((fork, commits))
}

/// The tip shares history with the landing ref, and every commit above the fork names the bead or
/// an in-flight sibling. A tip behind the landing ref is fine: the round merges it.
fn finishing_refusal(
    landref: &str,
    tip: &str,
    bead_id: &str,
    fork: Option<&str>,
    commits: &[Commit],
    in_flight: &dyn Fn(&str) -> bool,
) -> Option<String> {
    if fork.is_none() {
        return Some(format!("refused: {tip} shares no history with the landing ref {landref} — branch from {landref} and run `work submit` again"));
    }
    let unnamed = unnamed_commits(commits, bead_id, in_flight);
    if unnamed.is_empty() {
        return None;
    }
    Some(format!(
        "refused: these commits name neither {bead_id} nor a bead in flight in this repository:\n{}\nReword the tip with `git commit --amend -m \"{bead_id}: <subject>\"`, or earlier ones with `git rebase -i {landref}` (mark each `reword`), then run `work submit` again",
        unnamed.join("\n")
    ))
}

/// The commits (sha, subject, message) that name neither `bead_id` nor a bead `in_flight`, each
/// rendered as a refusal line.
fn unnamed_commits(
    commits: &[(String, String, String)],
    bead_id: &str,
    in_flight: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    commits
        .iter()
        .filter(|(_, _, message)| {
            !crate::git_evidence::message_names_bead(message, bead_id)
                && !named_beads(message, bead_id)
                    .iter()
                    .any(|b| b != bead_id && in_flight(b))
        })
        .map(|(sha, subject, _)| format!("  {} {subject}", &sha[..sha.len().min(12)]))
        .collect()
}

/// The whole bead ids a commit message names.
fn named_beads(message: &str, bead_id: &str) -> Vec<String> {
    spira_config::cite::citations(message, bead_id.split('-').next().unwrap_or_default())
}

/// A tip is submitted only on a recorded pass of its repository's compile-and-lint check; the
/// broker runs it (a model session has no `testenv`) and records the pass for that exact tip.
/// The repository comes from the bead's lifecycle row: a world or a fixture holds lifecycle rows
/// with no content behind them. Only a row that names none (one created at the claim, before the repo was recorded
/// at filing) falls back to the content store's repo: label.
fn lint_refusal(bead_id: &str, tip: &str, actor: &str) -> Option<(i32, String)> {
    let repo = match submit_repo(bead_id) {
        Ok(r) => r,
        Err(refusal) => return Some(refusal),
    };
    let args = ["lint".to_string(), tip.to_string(), repo];
    // batch-job: runs the repository's declared lint tiers, bounded just under the client's wait
    match crate::bd::tool("testenv", &args, None, actor, 280) {
        (0, _) => None,
        (1, out) => Some((REFUSED, out.trim_end().to_string())),
        (_, out) => Some((
            CANNOT_TELL,
            format!(
                "cannot tell: the compile-and-lint check could not run: {}",
                out.trim_end()
            ),
        )),
    }
}

#[derive(Debug, PartialEq)]
enum UnitRedError {
    Refused(String),
    CannotTell(String),
}

/// The note a submission's `--unit-red-on-base <id>` leaves on the submitting bead: the filed
/// bead that records the base red, and the failing tests the client's check row printed. `Err`
/// is a refusal or a lookup that could not tell; `Ok(None)` is a submission that names no base red.
fn unit_red_line(
    args: &[String],
    self_id: &str,
    exists: &dyn Fn(&str) -> Result<bool, String>,
) -> Result<Option<String>, UnitRedError> {
    use UnitRedError::{CannotTell, Refused};
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .filter(|v| !v.trim().is_empty())
    };
    if !args.iter().any(|a| a == "--unit-red-on-base") {
        return Ok(None);
    }
    let Some(id) = value("--unit-red-on-base") else {
        return Err(Refused(
            "refused: --unit-red-on-base needs the id of the bead recording the base red"
                .to_string(),
        ));
    };
    if id == self_id {
        return Err(Refused(format!(
            "refused: --unit-red-on-base {id} is this bead; file a bead recording the base red"
        )));
    }
    if !exists(id).map_err(CannotTell)? {
        return Err(Refused(format!(
            "refused: --unit-red-on-base {id} does not exist; file it first (work file-followup)"
        )));
    }
    let tests = value("--unit-red-tests")
        .map(String::as_str)
        .unwrap_or("(none printed)");
    Ok(Some(format!(
        "Unit red on base: {id} records it; failing tests the row printed: {tests}"
    )))
}

fn record_unit_red_on_base(bead_id: &str, args: &[String]) -> Result<(), (i32, String)> {
    let exists = |id: &str| match crate::bd::show(id) {
        Ok(_) => Ok(true),
        Err(e) if e.contains("no issue found matching") => Ok(false),
        Err(e) => Err(e),
    };
    match unit_red_line(args, bead_id, &exists) {
        Err(UnitRedError::CannotTell(e)) => Err((CANNOT_TELL, format!("cannot tell: {e}"))),
        Err(UnitRedError::Refused(e)) => Err((REFUSED, format!("work submit: {e}"))),
        Ok(None) => Ok(()),
        Ok(Some(line)) => crate::bd::note(bead_id, &line)
            .map(|_| ())
            .map_err(|e| (CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

/// A bead that declares a target closes only with a verdict (MET, CONTRADICTED, or SHORT with a
/// follow-on or escalation). The verdict is written to the bead as a note, where Sift reads it.
fn record_target_verdict(bead_id: &str, verb: &str, args: &[String]) -> Result<(), (i32, String)> {
    let text = match crate::bd::show(bead_id) {
        Ok(t) => t,
        Err(e) if e.contains("no issue found matching") => return Ok(()),
        Err(e) => return Err((CANNOT_TELL, format!("cannot tell: {e}"))),
    };
    let lookup = |id: &str| -> Result<Option<spira_config::target::Named>, String> {
        let Ok(shown) = crate::bd::show(id) else {
            return Ok(None);
        };
        Ok(Some(spira_config::target::Named {
            target: spira_config::target::parse_target(&shown),
            labels: crate::bd::labels(id)?,
        }))
    };
    let ask_label = spira_config::process::cfg("SPIRA_ASK_LABEL")
        .map_err(|e| (CANNOT_TELL, format!("cannot tell: {e}")))?;
    match spira_config::target::judge(
        spira_config::target::parse_target(&text).as_deref(),
        args,
        &lookup,
        bead_id,
        &ask_label,
    ) {
        Err(e) => Err((REFUSED, format!("work {verb}: {e}"))),
        Ok(None) => Ok(()),
        Ok(Some(line)) => crate::bd::note(bead_id, &line)
            .map(|_| ())
            .map_err(|e| (CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

/// What the gate recorded when it turned a tip red: the step and that step's message.
struct GateRedAt {
    step: Option<String>,
    message: Option<String>,
}

/// The refusal for a tip already red: a round's eject names its reasons, anything else is the
/// gate's red and names the step and message it recorded.
fn red_tip_refusal(
    bead_id: &str,
    tip: &str,
    round: Option<&str>,
    gate: Option<&GateRedAt>,
) -> String {
    let next = "change the tree (fix the named reds, rebase) and commit again before resubmitting";
    if let (None, Some(g)) = (round, gate) {
        let step = g
            .step
            .as_deref()
            .map(|s| format!(" at step {s}"))
            .unwrap_or_default();
        let message = g
            .message
            .as_deref()
            .map(|m| format!(": {m}"))
            .unwrap_or_default();
        return format!(
            "refused: {tip} is the tip the gate turned red for {bead_id}{step}{message} — {next}"
        );
    }
    let why = round.map(|r| format!(": {r}")).unwrap_or_default();
    format!("refused: {tip} is the tip a round ejected {bead_id} for as red{why} — {next}")
}

fn gate_red_at(bead_id: &str, tip: &str) -> Option<GateRedAt> {
    let (0, out) = crate::plane::call(&[s("plane-gate-red"), bead_id.to_string(), tip.to_string()])
    else {
        return None;
    };
    let answer: serde_json::Value = serde_json::from_str(&out).ok()?;
    answer["red"]
        .is_object()
        .then(|| gate_red_from(&answer["red"]))
        .flatten()
}

/// A step or message is present only when non-empty.
fn gate_red_from(red: &serde_json::Value) -> Option<GateRedAt> {
    let text = |k: &str| {
        red.get(k)
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Some(GateRedAt {
        step: text("step"),
        message: text("message"),
    })
}

/// The reason the newest round that ejected `bead_id` at `tip` gave.
fn ejected_reasons(bead_id: &str, tip: &str) -> Option<String> {
    let (0, out) = crate::plane::call(&[s("plane-ejected"), bead_id.to_string(), tip.to_string()])
    else {
        return None;
    };
    serde_json::from_str::<serde_json::Value>(&out).ok()?["reason"]
        .as_str()
        .map(str::to_string)
}

/// A mender's calls the queue already dropped ends without an event the machine would refuse.
fn mender_calls_closed(bead_id: &str, actor: &str) -> Option<(i32, String)> {
    if actor != "mender" {
        return None;
    }
    match crate::plane::bead(bead_id) {
        Ok(Some(row)) if row.state.is_terminal() => Some((
            0,
            format!(
                "{bead_id} is already {}; work done has nothing to do",
                row.state.as_str()
            ),
        )),
        _ => None,
    }
}

/// The failure a mender calls names in its body (`Batch:`, `Pass:`, `Suite:` lines).
fn calls_failure(text: &str) -> Option<(String, u32, String)> {
    let field = |k: &str| {
        text.lines()
            .find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string()))
    };
    Some((
        field("Batch: ")?,
        field("Pass: ")?.parse().ok()?,
        field("Suite: ")?,
    ))
}

/// Sent by `work test` itself around a compile, never typed: the client refuses it as a verb.
const COMPILE_VERB: &str = "compile";

/// `compile begin|end --pid P --start T` on the bead whose text is `calls`, as the `mending`
/// call on the failure that bead was filed for.
pub(crate) fn compile_argv(calls: &str, rest: &[String]) -> Result<Vec<String>, (i32, String)> {
    let call = split_reserved(rest);
    if call.actors != 1 || call.actor.as_deref() != Some("mender") {
        return Err((
            REFUSED,
            "refused: only a mender's compile is left out of a deadline".into(),
        ));
    }
    let edge = match call.args.first().map(String::as_str) {
        Some(e @ ("begin" | "end")) => format!("--{e}"),
        _ => return Err((CANNOT_TELL, "work compile: begin or end".into())),
    };
    let (batch, pass, suite) = calls_failure(calls).ok_or((
        REFUSED,
        "refused: this bead names no failure, so no deadline runs on it".to_string(),
    ))?;
    let mut argv: Vec<String> = ["mending", "compile", &batch, "--pass"]
        .map(String::from)
        .to_vec();
    argv.extend([pass.to_string(), s("--suite"), suite, edge]);
    argv.extend(call.args.into_iter().skip(1));
    argv.extend([s("--actor"), s("mender")]);
    Ok(argv)
}

fn cmd_compile(bead_id: &str, rest: &[String]) -> (i32, String) {
    let text = match crate::bd::show(bead_id) {
        Ok(t) => t,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    match compile_argv(&text, rest) {
        Ok(argv) => crate::plane::call(&argv),
        Err(e) => e,
    }
}

/// A mender's calls does not close DONE while the failure it was filed for is still unsettled:
/// the round would sit in attributing with nothing to move it.
fn unrecorded_outcome_refusal(bead_id: &str, actor: &str, verb: &str) -> Option<(i32, String)> {
    if actor != "mender" {
        return None;
    }
    let (batch, pass, suite) = calls_failure(&crate::bd::show(bead_id).ok()?)?;
    let row = crate::mending::fetch(&batch, pass, &suite).ok()??;
    if row.state.is_terminal() {
        return None;
    }
    Some((
        REFUSED,
        format!(
            "refused: work {verb} would close {bead_id} while {batch} pass {pass} {suite} is still {} — record it with `work mender outcome <spec> <mended|environment|flaky|return|unsure>`; if the calls names no spec, say so with `work note`",
            row.state.as_str()
        ),
    ))
}

fn already_finished_noop(bead_id: &str, state: bead::BeadState) -> Option<(i32, String)> {
    match state {
        bead::BeadState::Done | bead::BeadState::Dropped => Some((
            0,
            format!("{bead_id} is already {}; nothing to do", state.as_str()),
        )),
        _ => None,
    }
}

fn cmd_done(bead_id: &str, args: &[String]) -> (i32, String) {
    if let Some(refusal) = unanswered_amendment_refusal(bead_id) {
        return refusal;
    }
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    if let Some(quiet) = mender_calls_closed(bead_id, &actor) {
        return quiet;
    }
    if let Some(refusal) = unrecorded_outcome_refusal(bead_id, &actor, "done") {
        return refusal;
    }
    let Some(delivers) = flag(args, "--delivers") else {
        return (
            CANNOT_TELL,
            "work done: --delivers <path> is required".into(),
        );
    };
    match crate::plane::bead(bead_id) {
        Ok(Some(row)) => {
            if let Some(noop) = already_finished_noop(bead_id, row.state) {
                return noop;
            }
        }
        Ok(None) => {}
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e:?}")),
    }
    if actor == "groomer" {
        match crate::bd::labels(bead_id) {
            Ok(labels) if labels.iter().any(|l| l == GROOM_TRIGGER_MARKER) => {}
            Ok(_) if crate::plan::serving() => {
                let call = split_reserved(args);
                let mut argv = vec!["work".to_string(), bead_id.to_string(), "done".to_string()];
                argv.extend(call.args);
                return record_argv(
                    bead_id,
                    &actor,
                    &argv,
                    call.stdin.as_deref(),
                    exec_bound_ms("done"),
                );
            }
            Ok(_) => return release_untriggered_groom(bead_id, &actor),
            Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
        }
    }
    match crate::plane::bead(bead_id) {
        Ok(Some(row)) => {
            if let Some(refusal) = working_exit_refusal("done", "DONE", &row, &actor) {
                return refusal;
            }
        }
        Ok(None) => {}
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e:?}")),
    }
    // A pass is filed through bead.sh, which lc-serve cannot start.
    if actor != "groomer" && crate::plan::serving() {
        match owes_a_source_check_pass(bead_id) {
            Ok(false) => {}
            Ok(true) => {
                let call = split_reserved(args);
                let mut argv = vec!["work".to_string(), bead_id.to_string(), "done".to_string()];
                argv.extend(call.args);
                return record_argv(
                    bead_id,
                    &actor,
                    &argv,
                    call.stdin.as_deref(),
                    exec_bound_ms("done"),
                );
            }
            Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
        }
    }
    if actor != "groomer" {
        if let Err(refusal) = record_target_verdict(bead_id, "done", args) {
            return refusal;
        }
        if let Some(refusal) = red_tracker_done_refusal(bead_id) {
            return refusal;
        }
        if let Some(refusal) = skuld_draft_refusal(bead_id) {
            return refusal;
        }
        if let Some(refusal) = skuld_review_apply(bead_id) {
            return refusal;
        }
        if flag(args, "--after-ask").is_none() && released_on_ask_history(bead_id) {
            return (
                REFUSED,
                format!(
                    "refused: work done: {bead_id} was released on an unanswered-or-answered ask and has not landed anything; DONE would read as success. \
                     Submit the work, ask again with `work blocked`, or state what the answer settled with --after-ask \"<what the reply decided>\""
                ),
            );
        }
        if let Some(refusal) = steward_done_refusal(bead_id, flag(args, "--no-verdict").as_deref())
        {
            return refusal;
        }
    }
    let delivers = match flag(args, "--after-ask") {
        Some(settled) => format!("{delivers} (after ask: {settled})"),
        None => delivers,
    };
    crate::plane::apply(bead_id, &actor, BeadEventKind::Done { delivers })
}

fn cmd_verdict(bead_id: &str, rest: &[String]) -> (i32, String) {
    let call = split_reserved(rest);
    match crate::steward_pass::verdict(
        bead_id,
        &call.args,
        call.stdin.as_deref(),
        &mut crate::steward_pass::Live,
    ) {
        Ok(text) => (0, text),
        Err(refusal) => refusal,
    }
}

fn cmd_source_verdict(
    bead_id: &str,
    rest: &[String],
    world: &mut dyn crate::source_check::World,
) -> (i32, String) {
    let call = split_reserved(rest);
    match crate::source_check::verdict(bead_id, &call.args, call.stdin.as_deref(), world) {
        Ok(text) => (0, text),
        Err(refusal) => refusal,
    }
}

fn cmd_issue_match(bead_id: &str, rest: &[String]) -> (i32, String) {
    let call = split_reserved(rest);
    let mut world = crate::issue_match::Live;
    match crate::issue_match::verb(&mut world, bead_id, &call.args, call.stdin.as_deref()) {
        Ok(text) => (0, text),
        Err(refusal) => refusal,
    }
}

/// Whether this Done files a pass, which starts `bead.sh`. A review that is refused files
/// nothing, so its refusal is left to the Done that meets it.
fn owes_a_source_check_pass(bead_id: &str) -> Result<bool, String> {
    if !skuld_labelled(bead_id).map_err(|(_, e)| e)? || !source_check_rostered()? {
        return Ok(false);
    }
    let review = review_of(bead_id, &LiveHeld)?;
    match review.sort_reviews(true, &LiveHeld) {
        Ok(sorted) => review
            .passes_owed(&sorted.now, &LiveHeld)
            .map(|owed| !owed.is_empty())
            .map_err(|(_, e)| e),
        Err((REFUSED, _)) => Ok(false),
        Err((_, e)) => Err(e),
    }
}

/// What a Done owes: a source-check or steward pass ends only with its verdicts recorded.
fn steward_done_refusal(bead_id: &str, no_verdict: Option<&str>) -> Option<(i32, String)> {
    let read = crate::bd::labels(bead_id).and_then(|l| {
        Ok((
            l,
            spira_config::process::cfg("SPIRA_STEWARD_LABEL")?,
            spira_config::process::cfg("SPIRA_SOURCE_CHECK_LABEL")?,
        ))
    });
    let (labels, steward, source_check) = match read {
        Ok(r) => r,
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    };
    match spira_config::process::cfg("SPIRA_ISSUE_MATCH_LABEL") {
        Ok(issue_match) if labels.contains(&issue_match) => {
            return crate::issue_match::done_refusal(&crate::issue_match::Live, bead_id)
        }
        Ok(_) => {}
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
    if labels.contains(&source_check) {
        return crate::source_check::unjudged(bead_id, &crate::source_check::Live);
    }
    if labels.contains(&steward) {
        return crate::steward_pass::done_refusal(
            bead_id,
            no_verdict,
            &mut crate::steward_pass::Live,
        );
    }
    None
}

/// A bead leaves WORKING only by an exit its claiming rune declares (`RUNE_WORKING_EXITS`);
/// the refusal names the rune, the attempted state and the exits it may take.
/// Asks the bead machine itself whether this row's state takes a submit, before any check
/// spends time on a tip that could never be recorded.
fn submit_state_refusal(row: &bead::LifecycleRow, tip: &str) -> Option<(i32, String)> {
    let ev = bead::BeadEvent {
        expect: row.state,
        version: row.version,
        kind: BeadEventKind::Submit {
            tip: tip.to_string(),
        },
        actor: String::new(),
        at: None,
    };
    let Some(lifecycle::Refusal::IllegalTransition { .. } | lifecycle::Refusal::Terminal { .. }) =
        bead::apply(row, &ev).refusal
    else {
        return None;
    };
    let (id, state) = (&row.bead_id, row.state.as_str());
    let way_out = match row.state {
        bead::BeadState::Ready | bead::BeadState::Rework => "claim it first".to_string(),
        s if s.is_terminal() => format!("it is already {state}; there is nothing left to submit"),
        _ => format!("{state} is not the holder's to move"),
    };
    Some((
        REFUSED,
        format!("refused: {id} is {state}, not WORKING — {way_out}"),
    ))
}

fn working_exit_refusal(
    verb: &str,
    exit: &str,
    row: &bead::LifecycleRow,
    actor: &str,
) -> Option<(i32, String)> {
    if row.state != bead::BeadState::Working {
        return None;
    }
    match spira_config::resolve::locate_home_for_process() {
        Ok(home) => working_exit_refusal_in(
            &spira_config::runes::runes_dir(std::path::Path::new(&home)),
            verb,
            exit,
            row,
            actor,
        ),
        Err(e) => Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

fn working_exit_refusal_in(
    runes: &std::path::Path,
    verb: &str,
    exit: &str,
    row: &bead::LifecycleRow,
    actor: &str,
) -> Option<(i32, String)> {
    if row.state != bead::BeadState::Working {
        return None;
    }
    let rune = row.persona.clone().unwrap_or_else(|| actor.to_string());
    let exits = match spira_config::runes::working_exits_in(runes, &rune) {
        Ok(e) => e,
        Err(e) => return Some((REFUSED, format!("refused: work {verb}: {e}"))),
    };
    working_exit_check(verb, exit, &rune, &exits)
}

fn working_exit_check(
    verb: &str,
    exit: &str,
    rune: &str,
    exits: &[String],
) -> Option<(i32, String)> {
    if exits.iter().any(|e| e == exit) {
        return None;
    }
    let declares = |want: &str| exits.iter().any(|e| e == want);
    let next = match exit {
        "DONE" if declares("SUBMITTED") => "commit the work and run `work submit`; if the deliverable is not code, ask with `work blocked` that this bead be closed, naming what it delivered",
        "SUBMITTED" if declares("DONE") => "close it with `work done --delivers \"<what you produced>\"`",
        _ => "ask with `work blocked`",
    };
    Some((
        REFUSED,
        format!("refused: work {verb}: rune {rune} may not leave WORKING for {exit}; its exits are {}; {next}", exits.join(" ")),
    ))
}

fn red_tracker_done_refusal(bead_id: &str) -> Option<(i32, String)> {
    let label = match spira_config::process::cfg("SPIRA_RED_TRACKER_LABEL") {
        Ok(l) => l,
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    };
    match crate::bd::labels(bead_id) {
        Ok(labels) if !label.is_empty() && labels.contains(&label) => Some((
            REFUSED,
            format!(
                "refused: work done: {bead_id} is a {label} bead and DONE would read as a handled red with no fix landed. \
                 Submit a fix that lands, or park it with `work blocked` and a reason"
            ),
        )),
        Ok(_) => None,
        Err(e) => Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

fn skuld_draft_refusal(bead_id: &str) -> Option<(i32, String)> {
    let label = match spira_config::process::cfg("SPIRA_SKULD_LABEL") {
        Ok(l) => l,
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    };
    let labels = match crate::bd::labels(bead_id) {
        Ok(l) => l,
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    };
    if label.is_empty() || !labels.contains(&label) {
        return None;
    }
    match session_of(bead_id) {
        Ok(notes) => skuld_draft_notes_refusal(bead_id, &notes).or_else(|| {
            if !drafts::depends::reads_needed(
                drafts::last_drafts(&notes).iter().map(|(_, b)| b.as_str()),
            ) {
                return None;
            }
            match review_of(bead_id, &LiveHeld) {
                Ok(review) => skuld_depends_refusal(
                    bead_id,
                    &notes,
                    &review.dependents,
                    &crate::depends::Live,
                ),
                Err(e) => Some((CANNOT_TELL, format!("cannot tell: {e}"))),
            }
        }),
        Err(e) => Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

/// The refusal a `Depends:` line earns by what it names. A replacement, and a draft that becomes
/// one of `followups`' body, is filed as no new item and so may name no reference.
fn skuld_depends_refusal(
    bead_id: &str,
    notes: &::bead::Session,
    followups: &[(String, String)],
    store: &dyn drafts::depends::Store,
) -> Option<(i32, String)> {
    let new_item = |title: &str| {
        ::bead::replaced_by(notes, title).is_none()
            && !followups.iter().any(|(_, t)| t.trim() == title)
    };
    match drafts::depends::done_refusals(bead_id, notes, &new_item, store) {
        Ok(found) if found.is_empty() => None,
        Ok(found) => Some((
            REFUSED,
            format!(
                "refused: work done: {bead_id} holds a `Depends:` line no filing could follow. {}\n{}\nResend the whole draft with `work note` and run `work done` again",
                drafts::depends::FORM_RULE,
                found.join("\n")
            ),
        )),
        Err(e) => Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

/// The drafts side of `id`'s notes: what its own session wrote.
fn session_of(id: &str) -> Result<::bead::Session, String> {
    ::bead::Session::read(&crate::bd::notes(id)?, &crate::bd::metadata(id)?).map_err(|e| e.why(id))
}

/// What a request's review is built from.
trait Reading {
    fn description(&self, id: &str) -> Result<String, String>;
    fn metadata(&self, id: &str) -> Result<serde_json::Map<String, serde_json::Value>, String>;
    fn notes(&self, id: &str) -> Result<String, String>;
    fn blocked_dependents(&self, id: &str) -> Result<Vec<crate::bd::Dependent>, String>;
}

/// What `id` holds unapplied; notes are read only when the metadata marks something held, so an
/// origin with nothing held needs no writer record.
fn held_by(id: &str) -> Result<Vec<(String, String)>, String> {
    let metadata = crate::bd::metadata(id)?;
    if !drafts::holds_any(&metadata) {
        return Ok(Vec::new());
    }
    Ok(::bead::held(&session_of(id)?, &metadata))
}

/// A Skuld request's notes as it applies them: the reviews and amendments its follow-ups and
/// items take.
struct Review {
    request: String,
    notes: ::bead::Session,
    metadata: serde_json::Map<String, serde_json::Value>,
    filed: Option<(String, String)>,
    /// The (follow-up, bound bead) of a follow-up's review, which a split piece's is not.
    followup_of: Option<(String, String)>,
    /// The follow-ups the notes review: this request's, or its origin's when it redrafts one.
    dependents: Vec<(String, String)>,
    /// The origin a redraft descends from and its held marks, which the redraft's apply clears.
    origin: Option<(String, Vec<(String, String)>)>,
}

fn review_of(request: &str, r: &dyn Reading) -> Result<Review, String> {
    let description = r.description(request)?;
    let metadata = r.metadata(request)?;
    let notes = ::bead::Session::read(&r.notes(request)?, &metadata).map_err(|e| e.why(request))?;
    let origin = ::bead::steward::redraft_of(&description).map(str::to_string);
    let source = origin.as_deref().unwrap_or(request);
    let reviewed = match &origin {
        Some(o) => r.description(o)?,
        None => description.clone(),
    };
    let filed = ::bead::review_filed_from(&reviewed);
    let followup_of = ::bead::followup_filed_from(&reviewed);
    // A closed follow-up still owes an amendment its evidence and the filer's note.
    let amends = ::bead::amend_notes(&notes);
    let dependents = r
        .blocked_dependents(source)?
        .into_iter()
        .filter(|d| d.open || amends.iter().any(|a| a.title == d.title.trim()))
        .filter(|d| {
            origin.is_none()
                || ::bead::draft_body(&notes, &d.title).is_some()
                || amends.iter().any(|a| a.title == d.title.trim())
        })
        .map(|d| (d.id, d.title))
        .collect();
    // Metadata alone: an origin's unreadable notes must not refuse its redraft.
    let origin = match origin {
        Some(o) => {
            let marks = drafts::held_marks(&r.metadata(&o)?);
            Some((o, marks))
        }
        None => None,
    };
    Ok(Review {
        request: request.to_string(),
        notes,
        metadata,
        filed,
        followup_of,
        dependents,
        origin,
    })
}

fn skuld_labelled(bead_id: &str) -> Result<bool, (i32, String)> {
    let cannot = |e: String| (CANNOT_TELL, format!("cannot tell: {e}"));
    let label = spira_config::process::cfg("SPIRA_SKULD_LABEL").map_err(cannot)?;
    let labels = crate::bd::labels(bead_id).map_err(cannot)?;
    Ok(!label.is_empty() && labels.contains(&label))
}

/// Whether the install's roster holds the source check.
fn source_check_rostered() -> Result<bool, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let roster = spira_config::process::cfg("SPIRA_RUNES")?;
    Ok(
        spira_config::runes::spira_runes(&home, Some(roster.as_str()))
            .split_whitespace()
            .any(|r| r == ::bead::source_check::RUNE),
    )
}

/// A Skuld request takes its notes before it is done: where the source check is in force its
/// reviews and amendments are held for it, and an express follow-up's review applies now; where
/// it is not, each follow-up takes its draft as a body, or is folded into the waiting item its
/// amendment names, and a request that reviews nothing adds its amendments' evidence to their
/// items. `None` lets `Done` proceed.
///
/// Only the request's notes are read: its description shows the headings as a template.
fn skuld_review_apply(bead_id: &str) -> Option<(i32, String)> {
    match skuld_labelled(bead_id) {
        Ok(true) => {}
        Ok(false) => return None,
        Err(refusal) => return Some(refusal),
    }
    let rostered = match source_check_rostered() {
        Ok(r) => r,
        Err(e) => {
            return Some((
                CANNOT_TELL,
                format!("cannot tell: whether source-check is rostered: {e}"),
            ))
        }
    };
    match review_of(bead_id, &LiveHeld) {
        Ok(review) => review.on_done(rostered, &LiveHeld),
        Err(e) => Some((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

/// What applying a request's notes does to the world.
trait Applying: ::bead::settle::Releasing {
    /// Whether `id` is done with, so nothing more will be written on it.
    fn ended(&self, id: &str) -> Result<bool, String>;
    /// The request's metadata as it stands now.
    fn metadata_now(
        &self,
        request: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, String>;
    /// Whether `id`'s body already is `body`.
    fn has_body(&self, id: &str, body: &str) -> Result<bool, String>;
    fn item(&self, id: &str) -> Result<Item, String>;
    fn replace(&self, id: &str, body: &str) -> Result<(), String>;
    fn supersede(&self, dep: &str, survivor: &str) -> Result<(), String>;
    /// Sets `key=value` on the request.
    fn record(&self, request: &str, key_value: &str) -> Result<(), String>;
    /// The reason of `dep`'s manual hold, `Some(None)` without one; `None` once `dep` has ended.
    fn manual_hold(&self, dep: &str) -> Result<Option<Option<String>>, String>;
    fn set_manual_hold(&self, dep: &str, why: String) -> Result<(), String>;
    /// Lifts the source check's hold on `dep`; false where it holds none.
    fn release(&self, dep: &str) -> Result<bool, String>;
    fn express(&self, dep: &str) -> Result<bool, String>;
    /// Whether the source check is in force.
    fn rostered(&self) -> Result<bool, String>;
    /// Whether a source-check pass of `request` already waits on `dep`.
    fn pass_waits(&self, request: &str, dep: &str) -> Result<bool, String>;
    /// Files the source-check pass that reads `dep` once it lands.
    fn pass_over(&self, request: &str, dep: &str, drafts: &str) -> Result<(), String>;
    /// The (target, kind) of each edge `id` has onto another bead.
    fn edges(&self, id: &str) -> Result<Vec<(String, String)>, String>;
    fn unlink(&self, id: &str, on: &str) -> Result<(), String>;
    fn block(&self, id: &str, on: &str) -> Result<(), String>;

    /// Keeps `dep` unclaimable until the source check lets `request`'s review apply. A review
    /// hold naming another request is re-pointed; a hold of any other reason stands.
    fn hold(&self, dep: &str, request: &str, why: String) -> Result<(), String> {
        let ours = match self.manual_hold(dep)? {
            None => false,
            Some(None) => true,
            Some(Some(why)) => {
                ::bead::source_check::held_for(&why).is_some_and(|named| named != request)
            }
        };
        if !ours {
            return Ok(());
        }
        self.set_manual_hold(dep, why)
    }

    /// Makes `id` wait on `on` by a `blocks` edge, once. A pair holds one edge, so any other
    /// (a child's `parent-child`) gives way to it.
    fn wait_on(&self, id: &str, on: &str) -> Result<(), String> {
        match self.edges(id)?.iter().find(|(target, _)| target == on) {
            Some((_, kind)) if kind == "blocks" => return Ok(()),
            Some(_) => self.unlink(id, on)?,
            None => {}
        }
        self.block(id, on)
    }
}

/// Whether a follow-up's draft must wait on the bead it was filed from: not once that bead has
/// landed, nor where it waits on the follow-up (a pilgrim's, a prerequisite's).
pub(crate) fn waits_for_filer(
    followup: &str,
    state: Option<bead::BeadState>,
    waits_on: &[String],
) -> bool {
    state != Some(bead::BeadState::Landed) && !waits_on.iter().any(|w| w == followup)
}

impl Review {
    fn held_value(&self, title: &str, value: &str) -> String {
        format!(
            "{}={value}",
            ::bead::draft_key(::bead::DraftMark::Held, title)
        )
    }

    /// `work done`: judges everything, holds or applies it, and releases what a settled request
    /// still holds.
    fn on_done(&self, rostered: bool, w: &dyn Applying) -> Option<(i32, String)> {
        if let Some(refusal) = self.hold_or_apply(rostered, w) {
            return Some(refusal);
        }
        self.release_settled(w).err().map(|e| {
            // Lets `skuld-apply` finish this while the request is still WORKING.
            let _ = w.record(&self.request, &format!("{RELEASE_OWED}=1"));
            (CANNOT_TELL, format!("cannot tell: {0} was left WORKING; a follow-up it holds was not released (run work done again, or spira-lc skuld-apply {0}): {e}", self.request))
        })
    }

    fn release_settled(&self, w: &dyn Applying) -> Result<Vec<String>, String> {
        release_settled(&self.request, w, || Ok(self.notes.clone()))
    }

    /// A request not yet done, a fresh redraft say, has settled nothing though nothing of it is
    /// outstanding.
    fn release_on_apply(&self, w: &dyn Applying) -> Result<Vec<String>, String> {
        if !self.metadata.contains_key(RELEASE_OWED) && !w.ended(&self.request)? {
            return Ok(Vec::new());
        }
        self.release_settled(w)
    }

    fn hold_or_apply(&self, rostered: bool, w: &dyn Applying) -> Option<(i32, String)> {
        let item = |id: &str| w.item(id);
        if let Some(refusal) = judge_replacements(&self.request, &self.notes, &item) {
            return Some(refusal);
        }
        if self.dependents.is_empty() {
            let amends = ::bead::amend_notes(&self.notes);
            if !rostered {
                return apply_amends(&self.request, &amends, item, |id, t| w.note(id, t));
            }
            if let Some(refusal) = judge_amends(&self.request, &amends, &item) {
                return Some(refusal);
            }
            for a in amends {
                if let Err(e) = w.record(&self.request, &self.held_value(&a.title, &a.survivor)) {
                    return Some((CANNOT_TELL, format!("cannot tell: {} was left WORKING; the amendment of {} could not be held for the source check (run work done again): {e}", self.request, a.survivor)));
                }
            }
            return None;
        }
        let Sorted { now, later } = match self.sort_reviews(rostered, w) {
            Ok(sorted) => sorted,
            Err(refusal) => return Some(refusal),
        };
        for (dep, _) in &later {
            let title = self.title_of(dep);
            let why = match self.owed(&title).first() {
                Some(step) => ::bead::source_check::owed_hold_why(&self.request, &step.who),
                None => ::bead::source_check::hold_why(&self.request),
            };
            let fault = w
                .hold(dep, &self.request, why)
                .and_then(|()| w.record(&self.request, &self.held_value(&title, dep)));
            if let Err(e) = fault {
                return Some((CANNOT_TELL, format!("cannot tell: {} was left WORKING; {dep} could not be held for the source check (run work done again): {e}", self.request)));
            }
        }
        if rostered {
            let unfiled = |dep: &str, e: String| {
                Some((CANNOT_TELL, format!("cannot tell: {} was left WORKING; the source-check pass that reads {dep} once it lands was not filed (run work done again): {e}", self.request)))
            };
            let owed = match self.passes_owed(&now, w) {
                Ok(owed) => owed,
                Err((dep, e)) => return unfiled(dep, e),
            };
            for (dep, title) in owed {
                let judged = self.judged(title);
                let drafts = ::bead::source_check::fingerprint(&[judged]);
                if let Err(e) = w.pass_over(&self.request, dep, &drafts) {
                    return unfiled(dep, e);
                }
            }
        }
        let own_amends: Vec<String> = now
            .iter()
            .filter(|(dep, v)| matches!(v, Verdict::Amend { survivor, .. } if survivor == dep))
            .map(|(dep, _)| dep.clone())
            .collect();
        if let Some(refusal) = self.apply(now, w) {
            return Some(refusal);
        }
        for dep in own_amends {
            if let Err(e) = w.release(&dep) {
                return Some((CANNOT_TELL, format!("cannot tell: {} was left WORKING; the evidence was noted on {dep}, but its hold was not lifted (run work done again): {e}", self.request)));
            }
        }
        None
    }

    /// Judges every follow-up's note, and sorts them into those that take it now and those held
    /// for the source check.
    fn sort_reviews(&self, rostered: bool, w: &dyn Applying) -> Result<Sorted, (i32, String)> {
        let verdicts = judge_reviews(
            &self.request,
            &self.dependents,
            &self.notes,
            |id| w.item(id),
            |dep, a| self.folded_already(w, dep, a),
        )?;
        let (mut now, mut later) = (Vec::new(), Vec::new());
        for (dep, verdict) in verdicts {
            let owes = matches!(&verdict, Verdict::Draft(_, title) if !self.owed(title).is_empty());
            let express = !owes
                && (!rostered
                    || w.express(&dep).map_err(|e| {
                        (
                            CANNOT_TELL,
                            format!("cannot tell: whether {dep} is express: {e}"),
                        )
                    })?);
            if express {
                now.push((dep, verdict))
            } else {
                later.push((dep, verdict))
            }
        }
        Ok(Sorted { now, later })
    }

    /// The source-check passes still to file, as (follow-up, draft title): one over each draft
    /// applied now that none waits on. An error names the follow-up it met.
    fn passes_owed<'a>(
        &self,
        now: &'a [(String, Verdict)],
        w: &dyn Applying,
    ) -> Result<Vec<(&'a str, &'a str)>, (&'a str, String)> {
        let mut owed = Vec::new();
        for (dep, verdict) in now {
            if let Verdict::Draft(_, title) = verdict {
                if !w
                    .pass_waits(&self.request, dep)
                    .map_err(|e| (dep.as_str(), e))?
                {
                    owed.push((dep.as_str(), title.as_str()));
                }
            }
        }
        Ok(owed)
    }

    /// Whether the evidence of `dep` is already on the item it was folded into.
    fn folded_already(
        &self,
        w: &dyn Applying,
        dep: &str,
        a: &::bead::Amend,
    ) -> Result<bool, String> {
        let note = folded_note(&self.request, dep, self.filed.as_ref(), &a.evidence);
        w.noted(&a.survivor, &note)
    }

    /// The steps the draft `title` still owes before it is applied.
    fn owed(&self, title: &str) -> Vec<drafts::owed::Step> {
        drafts::owed::owed(&self.notes, &self.metadata, title)
    }

    /// Whether `title`, held over `id` for a step since recorded, needs no source check: none is
    /// in force, or `id` is express.
    fn unchecked_after_its_step(
        &self,
        w: &dyn Applying,
        title: &str,
        id: &str,
    ) -> Result<bool, String> {
        if drafts::owed::current(&self.notes, title).is_empty() {
            return Ok(false);
        }
        Ok(!w.rostered()? || w.express(id)?)
    }

    fn title_of(&self, dep: &str) -> String {
        self.dependents
            .iter()
            .find(|(d, _)| d == dep)
            .map(|(_, t)| t.clone())
            .unwrap_or_default()
    }

    fn judged(&self, title: &str) -> ::bead::source_check::Judged {
        ::bead::source_check::Judged {
            title: title.to_string(),
            digest: drafts::digest(
                &::bead::source_check::body_of(&self.notes, title).unwrap_or_default(),
            ),
        }
    }

    /// Makes a follow-up's draft wait on the unlanded bead it was filed from, and name it.
    fn wait_on_filer(
        &self,
        verdicts: &mut [(String, Verdict)],
        w: &dyn Applying,
    ) -> Result<(), (i32, String)> {
        let Some((followup, bound)) = &self.followup_of else {
            return Ok(());
        };
        for (dep, verdict) in verdicts {
            let Verdict::Draft(draft, _) = verdict else {
                continue;
            };
            if dep != followup {
                continue;
            }
            let failed = |e: String| {
                (CANNOT_TELL, format!("cannot tell: {} was left WORKING; {dep} could not be made to wait on {bound}, and its body was not replaced (run work done again): {e}", self.request))
            };
            let filer = w.item(bound).map_err(failed)?;
            if waits_for_filer(dep, filer.state, &filer.waits_on) {
                w.wait_on(dep, bound).map_err(failed)?;
                draft.body = ::bead::with_depends(&draft.body, bound);
            }
        }
        Ok(())
    }

    fn apply(
        &self,
        mut verdicts: Vec<(String, Verdict)>,
        w: &dyn Applying,
    ) -> Option<(i32, String)> {
        if let Err(refusal) = self.wait_on_filer(&mut verdicts, w) {
            return Some(refusal);
        }
        apply_verdicts(
            &self.request,
            self.filed.as_ref(),
            verdicts,
            |id, b| {
                if w.has_body(id, b)? {
                    Ok(())
                } else {
                    w.replace(id, b)
                }
            },
            |id, t| w.note(id, t),
            |d, s| w.supersede(d, s),
            |id, kv| w.record(id, kv),
        )
    }

    /// Whether the source check allows `title` as the notes now hold it: a match over it, or an
    /// overrule of it.
    fn allowed(&self, title: &str) -> bool {
        let j = self.judged(title);
        let on = |call| {
            ::bead::source_check::call_over(&self.metadata, &j.title, &j.digest) == Some(call)
        };
        on(::bead::source_check::Call::Match)
            || ::bead::source_check::overruled(&self.metadata, &j.title, &j.digest)
    }

    fn pass_over_unchecked(
        &self,
        unchecked: &[(String, String)],
        verdicts: &[(String, Verdict)],
        w: &dyn Applying,
    ) -> Result<(), (i32, String)> {
        let failed = |e: String| {
            (CANNOT_TELL, format!("cannot tell: {}: the source-check pass that reads it once it lands was not filed: {e}", self.request))
        };
        if unchecked.is_empty() || !w.rostered().map_err(failed)? {
            return Ok(());
        }
        for (dep, verdict) in verdicts {
            let Verdict::Draft(_, title) = verdict else {
                continue;
            };
            if unchecked.iter().any(|(_, id)| id == dep)
                && !w.pass_waits(&self.request, dep).map_err(failed)?
            {
                let drafts = ::bead::source_check::fingerprint(&[self.judged(title)]);
                w.pass_over(&self.request, dep, &drafts).map_err(failed)?;
            }
        }
        Ok(())
    }

    /// What is held and what lets it apply; the ids whose hold this run lifted. While any is not
    /// allowed, only those that owed a step are applied, so none waits on a sibling's match. The
    /// judgment comes before anything is applied, so a refusal changes nothing, and a repeat of an
    /// application that was cut short finishes it.
    fn on_allowed(&self, w: &dyn Applying) -> Result<Vec<String>, (i32, String)> {
        let mut held = ::bead::held(&self.notes, &self.metadata);
        held.retain(|(title, _)| self.owed(title).is_empty());
        // Applied with no verdict over them, so a pass still reads each once it lands.
        let mut unchecked = Vec::new();
        let mut waiting = std::collections::BTreeSet::new();
        for (title, id) in &held {
            if self.allowed(title) {
                continue;
            }
            let needs_none = self
                .unchecked_after_its_step(w, title, id)
                .map_err(|e| (CANNOT_TELL, format!("cannot tell: reading {id}: {e}")))?;
            if needs_none {
                unchecked.push((title.clone(), id.clone()));
            } else {
                waiting.insert(title.clone());
            }
        }
        if !waiting.is_empty() {
            held.retain(|(title, _)| {
                !waiting.contains(title) && !drafts::owed::current(&self.notes, title).is_empty()
            });
            if held.is_empty() {
                return Ok(Vec::new());
            }
        }
        let unfinished = |e: String| {
            (
                CANNOT_TELL,
                format!(
                    "cannot tell: {0} was applied but a follow-up it holds was not released (apply again: spira-lc skuld-apply {0}): {e}",
                    self.request
                ),
            )
        };
        if held.is_empty() {
            return self.release_on_apply(w).map_err(unfinished);
        }
        let amends = ::bead::amend_notes(&self.notes);
        let amend_of = |title: &str| amends.iter().find(|a| a.title == title);
        // Evidence already on the item it amends was applied by an earlier run; that item was
        // released by it, so it need not still be waiting.
        let mut pending = Vec::new();
        for (title, id) in &held {
            let applied = match amend_of(title).filter(|a| a.survivor == *id) {
                Some(a) => w
                    .noted(id, &amended_by(&self.request, &a.evidence))
                    .map_err(|e| (CANNOT_TELL, format!("cannot tell: reading {id}: {e}")))?,
                None => false,
            };
            if !applied {
                pending.push(title.as_str());
            }
        }
        let refuse_or = |refusal: Option<(i32, String)>| refusal.map_or(Ok(()), Err);
        if self.dependents.is_empty() {
            let owed: Vec<::bead::Amend> = ::bead::amend_notes(&self.notes)
                .into_iter()
                .filter(|a| pending.contains(&a.title.as_str()))
                .collect();
            refuse_or(apply_amends(
                &self.request,
                &owed,
                |id| w.item(id),
                |id, t| w.note(id, t),
            ))?;
        } else {
            let own: Vec<(String, String)> = self
                .dependents
                .iter()
                .filter(|(_, t)| pending.contains(&t.as_str()))
                .cloned()
                .collect();
            let verdicts = judge_reviews(
                &self.request,
                &own,
                &self.notes,
                |id| w.item(id),
                |dep, a| self.folded_already(w, dep, a),
            )?;
            self.pass_over_unchecked(&unchecked, &verdicts, w)?;
            refuse_or(self.apply(verdicts, w))?;
        }
        let mut released = Vec::new();
        for (title, id) in &held {
            let survivor = amend_of(title).map(|a| &a.survivor).filter(|s| *s != id);
            let unreleased = |item: &str, e: String| {
                (
                    CANNOT_TELL,
                    format!(
                        "cannot tell: {} was applied but {item} was not released (apply again): {e}",
                        self.request
                    ),
                )
            };
            for item in [Some(id), survivor].into_iter().flatten() {
                if w.release(item).map_err(|e| unreleased(item, e))? {
                    released.push(item.clone());
                }
            }
            w.record(&self.request, &self.held_value(title, ""))
                .and_then(|()| {
                    self.origin
                        .iter()
                        .flat_map(|(origin, marks)| marks.iter().map(move |m| (origin, m)))
                        .filter(|(_, (_, marked))| marked == id)
                        .try_for_each(|(origin, (key, _))| w.record(origin, &format!("{key}=")))
                })
                .map_err(|e| unreleased(id, e))?;
        }
        released.extend(self.release_on_apply(w).map_err(unfinished)?);
        Ok(released)
    }
}

/// Set on a request whose `work done` could not release what it holds.
const RELEASE_OWED: &str = "skuld_release_owed";

/// [`::bead::settle::release_settled`] over the request's metadata as it stands.
fn release_settled(
    request: &str,
    w: &dyn Applying,
    notes: impl FnOnce() -> Result<::bead::Session, String>,
) -> Result<Vec<String>, String> {
    ::bead::settle::release_settled(request, w, || Ok((notes()?, w.metadata_now(request)?)))
}

/// `answer`, once what a filing or replacement it reports done settled is released.
fn released_after(
    request: &str,
    answer: (i32, String),
    notes: impl FnOnce() -> Result<::bead::Session, String>,
    w: &dyn Applying,
) -> (i32, String) {
    let done = answer.0 == 0
        && matches!(
            drafts::Filing::decode(&answer.1),
            Some(drafts::Filing::Done(_))
        );
    if !done {
        return answer;
    }
    match release_settled(request, w, notes) {
        Ok(_) => answer,
        Err(e) => cannot_tell(
            request,
            &format!("a follow-up it holds was not released (spira-lc skuld-apply {request} finishes it): {e}"),
        ),
    }
}

/// A request's judged follow-up notes: applied at Done, or held for the source check.
struct Sorted {
    now: Vec<(String, Verdict)>,
    later: Vec<(String, Verdict)>,
}

/// How the reason of the hold a held review places begins, so that only that hold is lifted.
struct LiveHeld;

impl Reading for LiveHeld {
    fn description(&self, id: &str) -> Result<String, String> {
        crate::bd::description(id)
    }
    fn metadata(&self, id: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        crate::bd::metadata(id)
    }
    fn notes(&self, id: &str) -> Result<String, String> {
        crate::bd::notes(id)
    }
    fn blocked_dependents(&self, id: &str) -> Result<Vec<crate::bd::Dependent>, String> {
        crate::bd::blocked_dependents(id)
    }
}

impl ::bead::settle::Releasing for LiveHeld {
    fn live(&self) -> Result<String, String> {
        match crate::plane::read(&[s("list"), s("--live")]) {
            (0, out) => Ok(out),
            (code, said) => Err(format!("listing the live rows: rc={code}: {said}")),
        }
    }
    fn successors(&self, request: &str) -> Result<Vec<String>, String> {
        ::bead::source_check::listed_successors(&skuld_requests()?, request)
    }
    fn noted(&self, id: &str, text: &str) -> Result<bool, String> {
        crate::bd::noted(id, text)
    }
    fn note(&self, id: &str, text: &str) -> Result<(), String> {
        crate::bd::amend_note(id, text)
    }
    fn rehold(&self, id: &str, why: String) -> Result<(), String> {
        self.set_manual_hold(id, why)
    }
    fn unhold(&self, id: &str) -> Result<(), String> {
        let lift = BeadEventKind::Unhold {
            kind: HoldKind::Manual,
            break_glass: Default::default(),
        };
        match crate::plane::apply(id, SKULD_PERSONA, lift) {
            (0, _) => Ok(()),
            (code, said) => Err(format!("rc={code}: {said}")),
        }
    }
}

impl Applying for LiveHeld {
    fn ended(&self, id: &str) -> Result<bool, String> {
        let row = crate::plane::bead(id).map_err(|e| format!("{e:?}"))?;
        Ok(row.is_some_and(|r| r.state.is_terminal()))
    }
    fn metadata_now(
        &self,
        request: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
        crate::bd::metadata(request)
    }
    fn has_body(&self, id: &str, body: &str) -> Result<bool, String> {
        Ok(crate::bd::description(id)?.trim_end() == body.trim_end())
    }
    fn item(&self, id: &str) -> Result<Item, String> {
        filed_item(id)
    }
    fn replace(&self, id: &str, body: &str) -> Result<(), String> {
        crate::bd::amend_replace(id, body)
    }
    fn supersede(&self, dep: &str, survivor: &str) -> Result<(), String> {
        supersede_into(dep, survivor)
    }
    fn record(&self, request: &str, key_value: &str) -> Result<(), String> {
        match key_value.split_once('=') {
            Some((key, value)) => crate::bd::request_metadata(request, key, value),
            None => Err(format!("not a key=value: {key_value}")),
        }
    }
    fn manual_hold(&self, dep: &str) -> Result<Option<Option<String>>, String> {
        let row = crate::plane::bead(dep).map_err(|e| format!("{e:?}"))?;
        Ok(row.filter(|r| !r.state.is_terminal()).map(|r| {
            r.holds
                .contains(&HoldKind::Manual)
                .then(|| r.manual_hold.and_then(|h| h.detail).unwrap_or_default())
        }))
    }
    fn set_manual_hold(&self, dep: &str, why: String) -> Result<(), String> {
        match crate::plane::apply(
            dep,
            SKULD_PERSONA,
            BeadEventKind::Hold {
                kind: HoldKind::Manual,
                cause: HoldCause::Sequencing,
                detail: Some(why),
            },
        ) {
            (0, _) => Ok(()),
            (code, said) => Err(format!("rc={code}: {said}")),
        }
    }
    fn release(&self, dep: &str) -> Result<bool, String> {
        let row = crate::plane::bead(dep).map_err(|e| format!("{e:?}"))?;
        let ours = |r: &lifecycle::bead::LifecycleRow| {
            r.holds.contains(&HoldKind::Manual)
                && r.manual_hold
                    .as_ref()
                    .and_then(|h| h.detail.as_deref())
                    .is_some_and(|d| d.starts_with(::bead::source_check::HOLD_WHY))
        };
        if row.is_none_or(|r| r.state.is_terminal() || !ours(&r)) {
            return Ok(false);
        }
        ::bead::settle::Releasing::unhold(self, dep).map(|()| true)
    }
    fn rostered(&self) -> Result<bool, String> {
        source_check_rostered()
    }
    fn express(&self, dep: &str) -> Result<bool, String> {
        Ok(crate::plane::bead(dep)
            .map_err(|e| format!("{e:?}"))?
            .is_some_and(|r| r.express))
    }
    fn pass_waits(&self, request: &str, dep: &str) -> Result<bool, String> {
        let title = pass_title_over(request, dep);
        Ok(crate::bd::blocked_dependents(dep)?
            .iter()
            .any(|d| d.title == title))
    }
    fn pass_over(&self, request: &str, dep: &str, drafts: &str) -> Result<(), String> {
        let title = pass_title_over(request, dep);
        let repo = crate::plane::repo(dep)
            .map_err(|e| format!("{e:?}"))?
            .ok_or_else(|| format!("{dep} names no repository"))?;
        let pass = ::bead::source_check::Pass {
            request: request.to_string(),
            repo: repo.clone(),
            ready: crate::db::now_epoch(),
            drafts: drafts.to_string(),
        };
        let body = format!("{}Item: {dep}\n", pass.body());
        let priority = crate::bd::priority(request)?.to_string();
        let id = crate::bd::file_child(
            &title,
            ::bead::source_check::RUNE,
            &repo,
            None,
            Some(&body),
            None,
            Some(&priority),
            crate::bd::Issue::Unstated,
            None,
            contract_fix(request)?,
        )?;
        self.block(&id, dep)
    }
    fn edges(&self, id: &str) -> Result<Vec<(String, String)>, String> {
        crate::bd::edges(id)
    }
    fn unlink(&self, id: &str, on: &str) -> Result<(), String> {
        crate::bd::write(&["dep", "remove", id, on]).map(drop)
    }
    fn block(&self, id: &str, on: &str) -> Result<(), String> {
        crate::bd::write(&["dep", "add", id, on, "--type", "blocks"]).map(drop)
    }
}

fn pass_title_over(request: &str, dep: &str) -> String {
    format!("{} ({dep})", ::bead::source_check::pass_title(request))
}

/// Applies the reviews and amendments of `request` that the source check allows.
pub(crate) fn apply_allowed(request: &str) -> Result<Vec<String>, (i32, String)> {
    match review_of(request, &LiveHeld) {
        Ok(review) => review.on_allowed(&LiveHeld),
        Err(e) => Err((CANNOT_TELL, format!("cannot tell: {e}"))),
    }
}

/// `spira-lc skuld-apply <request>`: applies the reviews and amendments the source check matched
/// or the operator overruled, and releases their follow-ups. With `--find`, prints the request
/// that holds the follow-up `<id>` instead, or `<id>` itself when it is such a request.
pub fn skuld_apply_verb(args: &[String]) -> (i32, String) {
    let usage = (
        REFUSED,
        "usage: spira-lc skuld-apply <request> | skuld-apply --find <id>".to_string(),
    );
    let (find, id) = match args {
        [id] => (false, id),
        [f, id] if f == "--find" => (true, id),
        _ => return usage,
    };
    let request = match held_request(id) {
        Ok(Some(r)) => r,
        Ok(None) => {
            return (
                REFUSED,
                format!("refused: {id} is no Skuld request, and no follow-up held by one"),
            )
        }
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    if find {
        return (0, request);
    }
    match apply_allowed(&request) {
        Ok(released) => (
            0,
            format!(
                "applied {request}: released {}",
                if released.is_empty() {
                    "nothing".to_string()
                } else {
                    released.join(" ")
                }
            ),
        ),
        Err(refusal) => refusal,
    }
}

/// The item `request` records the draft titled `title` as filed as.
fn filed_mark(request: &str, title: &str) -> Result<Option<String>, String> {
    Ok(crate::bd::metadata(request)?
        .get(&::bead::draft_key(::bead::DraftMark::Filed, title))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_string))
}

/// `bead.sh <args>` as the Concierge's own filing runs it, so every guard of a hand filing holds.
/// A `bead.sh` that cannot be found is no refusal of the draft.
fn as_the_concierge(args: &[String]) -> (i32, String) {
    as_the_concierge_with(args, None)
}

fn as_the_concierge_with(args: &[String], stdin: Option<&str>) -> (i32, String) {
    if let Err(e) = spira_config::release_env::tool("bead.sh") {
        return (CANNOT_TELL, format!("running bead.sh: {e}"));
    }
    crate::bd::tool_env(
        "bead.sh",
        args,
        stdin,
        drafts::FILER,
        TOOL_SECS,
        &[(::bead::CONCIERGE_ENV, "1")],
    )
}

fn answer(filing: drafts::Filing) -> (i32, String) {
    (0, filing.encode())
}

fn cannot_tell(what: &str, why: &str) -> (i32, String) {
    (CANNOT_TELL, format!("cannot tell: {what}: {why}"))
}

/// Records on `request` that `title` became `item`, where `bead.sh` did not.
fn mark_filed(request: &str, title: &str, item: &str) -> Result<(), String> {
    let mark = format!(
        "{}={item}",
        ::bead::draft_key(::bead::DraftMark::Filed, title)
    );
    crate::bd::write(&["update", request, "--set-metadata", &mark]).map(drop)
}

/// The answer for a draft standing filed as `item`, once it has the lifecycle row and the express
/// mark of its request: `bead.sh` records the draft before it writes either.
fn stands_filed(request: &str, item: &str) -> (i32, String) {
    let row = |id: &str| crate::plane::bead(id).map_err(|e| format!("{e:?}"));
    let complete = || -> Result<(), String> {
        if row(item)?.is_none() {
            let repo = crate::bd::repo_label(item)?.ok_or("it names no repository")?;
            let create = [s("create-bead"), s(item), s("--ready"), s("--repo"), repo];
            let (code, why) = crate::plane::call(&create);
            if code != 0 {
                return Err(format!("it has no lifecycle row: {why}"));
            }
        }
        if row(request)?.is_some_and(|r| r.express) && !row(item)?.is_some_and(|r| r.express) {
            let (code, why) = as_the_concierge(&[s("amend"), s(item), s("--express")]);
            if code != 0 {
                return Err(format!("it is not marked express: {}", why.trim()));
            }
        }
        Ok(())
    };
    match complete() {
        Ok(()) => answer(drafts::Filing::Done(item.to_string())),
        Err(e) => cannot_tell(item, &e),
    }
}

/// What a `bead.sh` run over the draft `title` came to. `item` is the one it must be for an
/// amend, else read from what it printed.
fn filing_outcome(
    request: &str,
    title: &str,
    item: Option<&str>,
    (code, out): (i32, String),
) -> (i32, String) {
    match filed_mark(request, title) {
        Ok(Some(id)) if item.is_some() => return answer(drafts::Filing::Done(id)),
        Ok(Some(id)) => return stands_filed(request, &id),
        Ok(None) => {}
        Err(e) => return cannot_tell(request, &e),
    }
    match code {
        0 => {
            let printed = out.split_whitespace().rfind(|w| drafts::is_bead_token(w));
            let Some(id) = item.or(printed) else {
                return cannot_tell(request, "bead.sh printed no id");
            };
            match mark_filed(request, title, id) {
                Ok(()) if item.is_some() => answer(drafts::Filing::Done(id.to_string())),
                Ok(()) => stands_filed(request, id),
                Err(e) => cannot_tell(request, &e),
            }
        }
        2 => answer(drafts::Filing::Refused(out.trim().to_string())),
        _ => cannot_tell(request, &format!("bead.sh exited {code}: {}", out.trim())),
    }
}

/// Whether `request` is labelled a contract fix, so what is filed from it says so too.
fn contract_fix(request: &str) -> Result<bool, String> {
    let labels = crate::bd::labels(request)?;
    Ok(labels
        .iter()
        .any(|l| l == spira_config::scoped_stop::CONTRACT_FIX_LABEL))
}

/// `work - skuld-file <request> <title> [--depends-on <id>]...`: files the request's draft as
/// `bead.sh file --drafted-by` does, or answers with the item it already stands filed as.
fn cmd_skuld_file(rest: &[String]) -> (i32, String) {
    let args = split_reserved(rest).args;
    let [request, title, depends @ ..] = args.as_slice() else {
        return (
            REFUSED,
            "refused: usage: work skuld-file <request> <title> [--depends-on <id>]...".to_string(),
        );
    };
    let filed = |answer| released_after(request, answer, || session_of(request), &LiveHeld);
    match filed_mark(request, title) {
        Ok(Some(id)) => return filed(stands_filed(request, &id)),
        Ok(None) => {}
        Err(e) => return cannot_tell(request, &e),
    }
    let read = || -> Result<(String, i64, bool, bool), String> {
        let repo = crate::bd::repo_label(request)?.ok_or("it names no repository")?;
        let express = crate::plane::bead(request)
            .map_err(|e| format!("{e:?}"))?
            .is_some_and(|r| r.express);
        Ok((
            repo,
            crate::bd::priority(request)?,
            express,
            contract_fix(request)?,
        ))
    };
    let (repo, priority, express, contract_fix) = match read() {
        Ok(r) => r,
        Err(e) => return cannot_tell(request, &e),
    };
    let priority = priority.to_string();
    let mut argv: Vec<String> = [
        "file",
        title,
        "--for",
        "builder",
        "--repo",
        &repo,
        "--priority",
        &priority,
        "--drafted-by",
        request,
    ]
    .map(str::to_string)
    .to_vec();
    argv.extend(express.then(|| s("--express")));
    argv.extend(contract_fix.then(|| s("--contract-fix")));
    argv.extend(depends.iter().cloned());
    let ran = as_the_concierge(&argv);
    // A reference that moved between the decider's read and the filing is a wait, not a refusal
    // of the text.
    if ran.0 == 2 && reference_moved(request, title, depends) {
        return answer(drafts::Filing::Waiting);
    }
    filed(filing_outcome(request, title, None, ran))
}

fn reference_moved(request: &str, title: &str, passed: &[String]) -> bool {
    let Ok(report) = drafts::depends::evaluate(request, &crate::depends::Live) else {
        return false;
    };
    report.drafts.get(title.trim()).is_some_and(|d| {
        !d.named.is_empty()
            && (d.unresolved().is_some()
                || d.resolved.values().flatten().any(|i| !passed.contains(i)))
    })
}

/// `work - skuld-amend <request> <item> <title>`: applies the request's replacement of `item` as
/// `bead.sh amend --replace --drafted-by` does, while the item waits.
fn cmd_skuld_amend(rest: &[String]) -> (i32, String) {
    let args = split_reserved(rest).args;
    let [request, item, title] = args.as_slice() else {
        return (
            REFUSED,
            "refused: usage: work skuld-amend <request> <item> <title>".to_string(),
        );
    };
    let applied = |answer| released_after(request, answer, || session_of(request), &LiveHeld);
    match filed_mark(request, title) {
        Ok(Some(id)) => return applied(answer(drafts::Filing::Done(id))),
        Ok(None) => {}
        Err(e) => return cannot_tell(request, &e),
    }
    let waiting = || match crate::plane::bead(item) {
        Ok(row) => Ok(row
            .is_some_and(|r| matches!(r.state, bead::BeadState::Ready | bead::BeadState::Rework))),
        Err(e) => Err(format!("{e:?}")),
    };
    match waiting() {
        Ok(true) => {}
        Ok(false) => return answer(drafts::Filing::Waiting),
        Err(e) => return cannot_tell(item, &e),
    }
    let argv = ["amend", item, "--replace", "--drafted-by", request].map(str::to_string);
    let ran = as_the_concierge(&argv);
    // A claim taken between the read and the write is a wait, not a refusal of the text.
    if ran.0 == 2 && matches!(waiting(), Ok(false)) {
        return answer(drafts::Filing::Waiting);
    }
    applied(filing_outcome(request, title, Some(item), ran))
}

/// What `request` still owes a redraft: its unfiled drafts no redraft made from it names, or
/// the redraft that already stands for them.
enum Owing {
    Stands(String),
    Unnamed(Vec<String>),
}

/// Every Skuld request, as `content list --descriptions --json` prints them.
fn skuld_requests() -> Result<String, String> {
    let label = spira_config::process::cfg("SPIRA_SKULD_LABEL")?;
    let list = [
        "list",
        "--label",
        &label,
        "--all",
        "--limit",
        "0",
        "--descriptions",
        "--json",
    ]
    .map(str::to_string);
    crate::bd::store(|sql, db| crate::content_sql::answer(sql, db, &list))
}

fn redraft_owing(request: &str) -> Result<Owing, String> {
    let made = ::bead::source_check::listed_redrafts(&skuld_requests()?, request)?;
    let metadata = crate::bd::metadata(request)?;
    let session = ::bead::Session::read(&crate::bd::notes(request)?, &metadata)
        .map_err(|e| e.why(request))?;
    let unfiled: Vec<String> = ::bead::draft_dispositions(&session, &metadata)
        .into_iter()
        .filter(|(_, d)| *d == ::bead::Disposition::Unfiled)
        .map(|(t, _)| t)
        .collect();
    Ok(owing(made, unfiled))
}

fn owing(made: Vec<(String, Vec<String>)>, unfiled: Vec<String>) -> Owing {
    let named = |t: &String| made.iter().any(|(_, names)| names.contains(t));
    let unnamed: Vec<String> = unfiled.iter().filter(|t| !named(t)).cloned().collect();
    let newest = made
        .iter()
        .rfind(|(_, names)| unfiled.iter().any(|t| names.contains(t)))
        .or_else(|| made.last());
    match newest {
        Some((id, _)) if unnamed.is_empty() => Owing::Stands(id.clone()),
        _ => Owing::Unnamed(unnamed),
    }
}

/// `work - skuld-redraft <request>`: files a redraft of the drafts no redraft of the request
/// names, as `bead.sh file --redraft-of` does, or answers with one that stands when every unfiled
/// draft is named. `Waiting` once no gaps stand.
fn cmd_skuld_redraft(rest: &[String]) -> (i32, String) {
    let args = split_reserved(rest).args;
    let [request] = args.as_slice() else {
        return (
            REFUSED,
            "refused: usage: skuld-redraft <request>".to_string(),
        );
    };
    let unnamed = match redraft_owing(request) {
        Ok(Owing::Stands(id)) => return stands_filed(request, &id),
        Ok(Owing::Unnamed(titles)) => titles,
        Err(e) => return cannot_tell(request, &e),
    };
    let read = || -> Result<Option<(Vec<String>, String)>, String> {
        let metadata = crate::bd::metadata(request)?;
        let notes = crate::bd::notes(request)?;
        let session = ::bead::Session::read(&notes, &metadata).map_err(|e| e.why(request))?;
        let Some(gaps) = ::bead::source_check::open_gaps(&session, &metadata) else {
            return Ok(None);
        };
        let title = crate::bd::title(request)?.ok_or("no such request")?;
        let repo = crate::bd::repo_label(request)?.ok_or("it names no repository")?;
        let priority = crate::bd::priority(request)?.to_string();
        let express = crate::plane::bead(request)
            .map_err(|e| format!("{e:?}"))?
            .is_some_and(|r| r.express);
        let description = crate::bd::description(request)?;
        let origin = ::bead::steward::redraft_of(&description).unwrap_or(request);
        let resolves = crate::steward_pass::has_issue(request, origin, crate::bd::github_ref)?;
        let rows: String = ::bead::source_check::failing_rows(&gaps.ledger)
            .iter()
            .map(|row| format!("- {row}\n"))
            .collect();
        let carried = ::bead::steward::without_redraft_line(&description);
        let body = format!(
            "{}\n\n## Source-check gaps ({request})\n\n{rows}\nThe whole ledger: `{}`\n\n{}",
            ::bead::steward::without_drafts_section(&carried).trim_end(),
            ::bead::source_check::ledger_command(request),
            ::bead::steward::drafts_section(&unnamed),
        );
        let mut argv: Vec<String> = [
            "file",
            &title,
            "--for",
            "skuld",
            "--repo",
            &repo,
            "--priority",
            &priority,
        ]
        .map(str::to_string)
        .to_vec();
        let issue = crate::bd::Issue::Redraft { request, resolves };
        argv.extend(issue.flags().iter().map(|f| f.to_string()));
        argv.push(s("--automatic-redraft"));
        argv.extend(express.then(|| s("--express")));
        argv.extend(contract_fix(request)?.then(|| s("--contract-fix")));
        argv.extend([s("--body-file"), s("-")]);
        Ok(Some((argv, body)))
    };
    let (argv, body) = match read() {
        Ok(Some(filing)) => filing,
        Ok(None) => return answer(drafts::Filing::Waiting),
        Err(e) => return cannot_tell(request, &e),
    };
    let (code, out) = as_the_concierge_with(&argv, Some(&body));
    match code {
        0 => match out.split_whitespace().rfind(|w| drafts::is_bead_token(w)) {
            Some(id) => answer(drafts::Filing::Done(id.to_string())),
            None => cannot_tell(request, "bead.sh printed no id"),
        },
        2 => answer(drafts::Filing::Refused(out.trim().to_string())),
        _ => cannot_tell(request, &format!("bead.sh exited {code}: {}", out.trim())),
    }
}

/// `work - skuld-decline <request> <title> <reason>`: declines the draft as `bead.sh
/// decline-draft` does; one already declined keeps its reason.
fn cmd_skuld_decline(rest: &[String]) -> (i32, String) {
    let args = split_reserved(rest).args;
    let [request, title, reason] = args.as_slice() else {
        return (
            REFUSED,
            "refused: usage: skuld-decline <request> <title> <reason>".to_string(),
        );
    };
    match crate::bd::metadata(request) {
        Ok(m) => decline_as_standing(&m, request, title, reason, as_the_concierge),
        Err(e) => cannot_tell(request, &e),
    }
}

/// Runs `decline-draft` even over a declined draft, under its standing reason, so a hold a
/// cut-short run left is still lifted.
fn decline_as_standing(
    metadata: &serde_json::Map<String, serde_json::Value>,
    request: &str,
    title: &str,
    reason: &str,
    run: impl FnOnce(&[String]) -> (i32, String),
) -> (i32, String) {
    let reason = drafts::declined_reason(metadata, title).unwrap_or_else(|| reason.to_string());
    let argv = [
        "decline-draft",
        "--request",
        request,
        "--title",
        title,
        "--reason",
        &reason,
    ]
    .map(str::to_string);
    let (code, out) = run(&argv);
    match code {
        0 => answer(drafts::Filing::Done(request.to_string())),
        2 => answer(drafts::Filing::Refused(out.trim().to_string())),
        _ => cannot_tell(request, &format!("bead.sh exited {code}: {}", out.trim())),
    }
}

/// `work - skuld-held <request>`: applies the held reviews whose steps before filing are recorded
/// done, as `skuld-apply` does; `Waiting` while nothing could be applied.
fn cmd_skuld_held(rest: &[String]) -> (i32, String) {
    let args = split_reserved(rest).args;
    let [request] = args.as_slice() else {
        return (REFUSED, "refused: usage: skuld-held <request>".to_string());
    };
    let before = match held_by(request) {
        Ok(h) => h,
        Err(e) => return cannot_tell(request, &e),
    };
    match apply_allowed(request) {
        Ok(_) => match held_by(request) {
            Ok(after) if after.len() < before.len() => {
                let applied: Vec<&str> = before
                    .iter()
                    .filter(|h| !after.contains(h))
                    .map(|(_, id)| id.as_str())
                    .collect();
                answer(drafts::Filing::Done(applied.join(" ")))
            }
            Ok(_) => answer(drafts::Filing::Waiting),
            Err(e) => cannot_tell(request, &e),
        },
        Err((REFUSED, why)) => answer(drafts::Filing::Refused(why)),
        Err(refusal) => refusal,
    }
}

/// The request whose held notes `id` is, or that holds the follow-up `id`.
fn held_request(id: &str) -> Result<Option<String>, String> {
    let skuld = spira_config::process::cfg("SPIRA_SKULD_LABEL")?;
    let is_request = |id: &str| -> Result<bool, String> {
        Ok(!skuld.is_empty() && crate::bd::labels(id)?.contains(&skuld))
    };
    if is_request(id)? {
        return Ok(Some(id.to_string()));
    }
    for (on, kind) in crate::bd::edges(id)? {
        if kind != "blocks" || !is_request(&on)? {
            continue;
        }
        let held = held_by(&on)?;
        if held.iter().any(|(_, held_id)| held_id == id) {
            return Ok(Some(on));
        }
    }
    Ok(None)
}

/// What an amendment is judged against: an item's lifecycle state and repo, and its title.
struct Item {
    state: Option<bead::BeadState>,
    superseded_by: Option<String>,
    repo: Option<String>,
    title: String,
    /// The items it has a `blocks` edge onto that have not ended.
    waits_on: Vec<String>,
}

/// `id`'s lifecycle state and the items it waits on.
pub(crate) fn waiting(id: &str) -> Result<(Option<bead::BeadState>, Vec<String>), String> {
    filed_item(id).map(|i| (i.state, i.waits_on))
}

fn filed_item(id: &str) -> Result<Item, String> {
    let row = crate::plane::bead(id).map_err(|e| format!("{e:?}"))?;
    let state = row.as_ref().map(|r| r.state);
    let superseded_by = row
        .filter(|r| r.state == bead::BeadState::Superseded)
        .and_then(|r| r.reason);
    let repo = crate::plane::repo(id).map_err(|e| format!("{e:?}"))?;
    Ok(Item {
        state,
        superseded_by,
        repo,
        title: crate::bd::title(id)?.unwrap_or_default(),
        waits_on: unended_blockers(id)?,
    })
}

fn unended_blockers(id: &str) -> Result<Vec<String>, String> {
    let mut unended = Vec::new();
    for (on, _) in crate::bd::edges(id)?
        .into_iter()
        .filter(|(_, kind)| kind == "blocks")
    {
        if !crate::plane::bead(&on)
            .map_err(|e| format!("{e:?}"))?
            .is_some_and(|r| r.state.is_terminal())
        {
            unended.push(on);
        }
    }
    Ok(unended)
}

/// Retires `dep` as SUPERSEDED by `survivor`, on its row and then in the content store. A row
/// already retired that way is left alone, so a repeat finishes the content half.
fn supersede_into(dep: &str, survivor: &str) -> Result<(), String> {
    // First, so that nothing waiting on `dep` is released by its closing.
    for waiter in crate::bd::blocked_dependents(dep)?
        .into_iter()
        .filter(|w| w.open)
    {
        if waiter.id != survivor {
            crate::bd::write(&["dep", "add", &waiter.id, survivor, "--type", "blocks"])?;
        }
        crate::bd::write(&["dep", "remove", &waiter.id, dep])?;
    }
    // A pair holds one edge, so any other would stop the `supersedes` edge below.
    if crate::bd::edges(dep)?
        .iter()
        .any(|(on, kind)| on == survivor && kind != "supersedes")
    {
        crate::bd::write(&["dep", "remove", dep, survivor])?;
    }
    let row = crate::plane::bead(dep).map_err(|e| format!("{e:?}"))?;
    if !row.is_some_and(|r| {
        r.state == bead::BeadState::Superseded && r.reason.as_deref() == Some(survivor)
    }) {
        let (code, out) = crate::plane::apply(
            dep,
            SKULD_PERSONA,
            BeadEventKind::Supersede {
                by: survivor.to_string(),
            },
        );
        if code != 0 {
            return Err(out);
        }
    }
    crate::bd::write(&["supersede", dep, "--with", survivor]).map(|_| ())
}

/// The survivor, when it is a waiting item of `repo`; else the refusal. `instead` is what to do
/// other than name another one.
fn waiting_survivor(
    item: &impl Fn(&str) -> Result<Item, String>,
    survivor: &str,
    repo: Option<&str>,
    instead: &str,
) -> Result<Item, (i32, String)> {
    let found = item(survivor)
        .map_err(|e| (CANNOT_TELL, format!("cannot tell: reading {survivor}: {e}")))?;
    let waiting = matches!(
        found.state,
        Some(bead::BeadState::Ready | bead::BeadState::Rework)
    );
    if waiting && repo.is_some() && found.repo.as_deref() == repo {
        return Ok(found);
    }
    let state = found.state.map_or("unknown", |s| s.as_str());
    let repo = repo.unwrap_or("an unnamed repo");
    Err((REFUSED, format!("refused: work done: {survivor} is {state}, not a waiting item of {repo}; {instead}name a waiting item")))
}

enum Verdict {
    Draft(::bead::Draft, String),
    Amend {
        evidence: String,
        survivor: String,
        survivor_title: String,
        retire: bool,
    },
}

/// Judges, then applies, every dependent's note: the whole of `work done` as the tests of its refusals run it.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn apply_reviews(
    request: &str,
    filed: Option<&(String, String)>,
    dependents: &[(String, String)],
    notes: &::bead::Session,
    item: impl Fn(&str) -> Result<Item, String>,
    replace: impl FnMut(&str, &str) -> Result<(), String>,
    note: impl FnMut(&str, &str) -> Result<(), String>,
    supersede: impl FnMut(&str, &str) -> Result<(), String>,
    record: impl FnMut(&str, &str) -> Result<(), String>,
) -> Option<(i32, String)> {
    match judge_reviews(request, dependents, notes, item, |_, _| Ok(false)) {
        Ok(verdicts) => apply_verdicts(request, filed, verdicts, replace, note, supersede, record),
        Err(refusal) => Some(refusal),
    }
}

/// Every dependent's note is judged before any of them is applied, so a refusal changes nothing.
fn judge_reviews(
    request: &str,
    dependents: &[(String, String)],
    notes: &::bead::Session,
    item: impl Fn(&str) -> Result<Item, String>,
    noted: impl Fn(&str, &::bead::Amend) -> Result<bool, String>,
) -> Result<Vec<(String, Verdict)>, (i32, String)> {
    let amends = ::bead::amend_notes(notes);
    let amend_of = |title: &str| amends.iter().find(|a| a.title == title.trim());
    let mut verdicts = Vec::new();
    for (dep, title) in dependents {
        let verdict = if let Some(a) = amend_of(title).filter(|a| a.survivor == *dep) {
            let repo = item(request)
                .map_err(|e| (CANNOT_TELL, format!("cannot tell: reading {request}: {e}")))?
                .repo;
            let own = waiting_survivor(
                &item,
                dep,
                repo.as_deref(),
                &format!("draft {dep} instead or "),
            )?;
            Verdict::Amend {
                evidence: a.evidence.clone(),
                survivor: a.survivor.clone(),
                survivor_title: own.title,
                retire: false,
            }
        } else if let Some(a) = amend_of(title) {
            if dependents.iter().any(|(d, t)| {
                *d == a.survivor && amend_of(t).is_some_and(|other| other.survivor != *d)
            }) {
                return Err((REFUSED, format!("refused: work done: {} is itself being folded by {request}; draft {dep} instead or name a waiting item", a.survivor)));
            }
            let followup = match item(dep) {
                Ok(i) => i,
                Err(e) => return Err((CANNOT_TELL, format!("cannot tell: reading {dep}: {e}"))),
            };
            // A repeat of a fold the row or the survivor already records: the survivor may have
            // moved on since.
            let folded = followup.superseded_by.as_deref() == Some(a.survivor.as_str());
            let ended = followup.state.is_some_and(|s| s.is_terminal());
            let moved = ended
                && !folded
                && noted(dep, a).map_err(|e| {
                    (
                        CANNOT_TELL,
                        format!("cannot tell: reading {}: {e}", a.survivor),
                    )
                })?;
            let survivor = if folded || moved {
                item(&a.survivor).map_err(|e| {
                    (
                        CANNOT_TELL,
                        format!("cannot tell: reading {}: {e}", a.survivor),
                    )
                })
            } else {
                waiting_survivor(
                    &item,
                    &a.survivor,
                    followup.repo.as_deref(),
                    &format!("draft {dep} instead or "),
                )
            };
            let retire = folded || !ended;
            let ordered: Vec<&str> = followup
                .waits_on
                .iter()
                .map(String::as_str)
                .filter(|w| *w != request && *w != a.survivor)
                .collect();
            if retire && !folded && !ordered.is_empty() {
                return Err((REFUSED, format!("refused: work done: {dep} waits on {}, an order {} would not keep; draft {dep} instead", ordered.join(" "), a.survivor)));
            }
            {
                let s = survivor?;
                Verdict::Amend {
                    evidence: a.evidence.clone(),
                    survivor: a.survivor.clone(),
                    survivor_title: s.title,
                    retire,
                }
            }
        } else if let Some(d) = ::bead::draft_body(notes, title) {
            Verdict::Draft(d, title.clone())
        } else {
            return Err((
                REFUSED,
                format!(
                    "refused: work done: {request} reviews {dep} (\"{title}\"); no note holds a draft headed \"### Draft: {title}\" or an amendment headed \"### Amend <survivor-id>: {title}\". \
                     Write one with work note - (the heading verbatim, a blank line, the text), then run work done again"
                ),
            ));
        };
        verdicts.push((dep.clone(), verdict));
    }
    Ok(verdicts)
}

/// Applies what [`judge_reviews`] found.
fn apply_verdicts(
    request: &str,
    filed: Option<&(String, String)>,
    verdicts: Vec<(String, Verdict)>,
    mut replace: impl FnMut(&str, &str) -> Result<(), String>,
    mut note: impl FnMut(&str, &str) -> Result<(), String>,
    mut supersede: impl FnMut(&str, &str) -> Result<(), String>,
    mut record: impl FnMut(&str, &str) -> Result<(), String>,
) -> Option<(i32, String)> {
    for (dep, verdict) in verdicts {
        match verdict {
            Verdict::Draft(d, title) => {
                if let Err(e) = replace(
                    &dep,
                    &format!("Drafted by Skuld: {request}\n\n{}\n", d.body),
                ) {
                    return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the draft could not replace the body of {dep}, which keeps waiting (run work done again): {e}")));
                }
                if let Some(open) = &d.open {
                    if let Err(e) = note(&dep, open) {
                        return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; {dep}'s body was replaced but the question could not be noted on it (run work done again): {e}")));
                    }
                }
                let mark = format!(
                    "{}={dep}",
                    ::bead::draft_key(::bead::DraftMark::Filed, &title)
                );
                if let Err(e) = record(request, &mark) {
                    return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; {dep}'s body was replaced but the draft could not be recorded on {request} (run work done again): {e}")));
                }
                crate::bd::record_event("spira_skuld_drafts_applied", "done");
            }
            // Its own survivor: nothing is folded or retired, so no filer is told.
            Verdict::Amend {
                evidence, survivor, ..
            } if survivor == dep => {
                if let Err(e) = note(&dep, &amended_by(request, &evidence)) {
                    return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the evidence could not be noted on {dep} (run work done again): {e}")));
                }
                crate::bd::record_event("spira_skuld_amendments_applied", "done");
            }
            Verdict::Amend {
                evidence,
                survivor,
                survivor_title,
                retire,
            } => {
                if let Err(e) = note(&survivor, &folded_note(request, &dep, filed, &evidence)) {
                    return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the evidence could not be noted on {survivor}, and {dep} was not retired (run work done again): {e}")));
                }
                // A follow-up that ended some other way has nothing to retire, and was not folded.
                if !retire {
                    if let Some((_, bound)) = filed {
                        let moved =
                            format!("{survivor} (\"{survivor_title}\") took the evidence of {dep}");
                        if let Err(e) = note(bound, &moved) {
                            return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the evidence was noted on {survivor}, but {bound} was not told `{moved}` (run work done again): {e}")));
                        }
                    }
                    crate::bd::record_event("spira_skuld_amendments_applied", "done");
                    continue;
                }
                if let Err(e) = supersede(&dep, &survivor) {
                    return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the evidence note was written on {survivor} but {dep} could not be superseded by it (run work done again): {e}")));
                }
                if let Some((_, bound)) = filed {
                    let folded = format!("{dep} was folded into {survivor} (\"{survivor_title}\")");
                    if let Err(e) = note(bound, &folded) {
                        return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the evidence was noted on {survivor} and {dep} superseded by it, but {bound} was not told `{folded}` (run work done again): {e}")));
                    }
                }
                crate::bd::record_event("spira_skuld_amendments_applied", "done");
            }
        }
    }
    None
}

fn folded_note(
    request: &str,
    dep: &str,
    filed: Option<&(String, String)>,
    evidence: &str,
) -> String {
    let from = filed.map_or(String::new(), |(filer, bound)| {
        format!(" filed by {filer} from {bound}")
    });
    format!("Amended by Skuld: {request}, from {dep}{from}\n\n{evidence}")
}

/// The refusal a request's replacements earn. `work done` applies none of them and notes none on
/// its item: `bead.sh amend --replace --drafted-by` applies each.
fn judge_replacements(
    request: &str,
    notes: &::bead::Session,
    item: &impl Fn(&str) -> Result<Item, String>,
) -> Option<(i32, String)> {
    let replacements = ::bead::replacements(notes);
    if replacements.is_empty() {
        return None;
    }
    let refuse = |why: String| {
        crate::bd::record_event("spira_skuld_refusals", "done");
        Some((REFUSED, format!("refused: work done: {why}")))
    };
    let read =
        |id: &str| item(id).map_err(|e| (CANNOT_TELL, format!("cannot tell: reading {id}: {e}")));
    let drafted: Vec<String> = notes
        .notes()
        .flat_map(drafts::heading_lines)
        .filter_map(|(_, _, h)| h.filter(|h| h.kind == ::bead::Kind::Draft))
        .map(|h| h.title)
        .collect();
    let repo = match read(request) {
        Ok(i) => i.repo,
        Err(refusal) => return Some(refusal),
    };
    for r in replacements {
        let head = ::bead::replace_heading(&r.id, &r.title);
        if drafted.contains(&r.title) {
            return refuse(format!("{request} holds a draft and a replacement both titled \"{0}\"; they share one record, so withdraw the one you do not mean: send its heading alone with `work note` (`### Draft: {0}` or `{head}`, nothing under it), then run work done again", r.title));
        }
        if ::bead::proposed_body(notes, &r.title).is_none() {
            return refuse(format!("`{head}` has no body; send `{head}`, a blank line, then the whole body with `work note`"));
        }
        let instead = format!("`{head}` replaces only such an item: draft it instead or ");
        let found = match waiting_survivor(item, &r.id, repo.as_deref(), &instead) {
            Ok(found) => found,
            Err(refusal) => {
                if refusal.0 == REFUSED {
                    crate::bd::record_event("spira_skuld_refusals", "done");
                }
                return Some(refusal);
            }
        };
        if found.title.trim() != r.title {
            return refuse(format!("`{head}` is headed \"{}\", but {} is titled \"{}\"; send the replacement again under the item's title", r.title, r.id, found.title.trim()));
        }
    }
    None
}

/// The refusal an amendment of a request with no follow-up to retire earns, before any is noted.
fn judge_amends(
    request: &str,
    amends: &[::bead::Amend],
    item: &impl Fn(&str) -> Result<Item, String>,
) -> Option<(i32, String)> {
    if amends.is_empty() {
        return None;
    }
    let repo = match item(request) {
        Ok(i) => i.repo,
        Err(e) => return Some((CANNOT_TELL, format!("cannot tell: reading {request}: {e}"))),
    };
    amends.iter().find_map(|a| {
        waiting_survivor(item, &a.survivor, repo.as_deref(), "draft instead or ").err()
    })
}

/// The note an amendment leaves on the item it amends without folding anything into it.
fn amended_by(request: &str, evidence: &str) -> String {
    format!("Amended by Skuld: {request}\n\n{evidence}")
}

/// A request with no follow-up to retire: each amendment's evidence goes onto its waiting item.
fn apply_amends(
    request: &str,
    amends: &[::bead::Amend],
    item: impl Fn(&str) -> Result<Item, String>,
    mut note: impl FnMut(&str, &str) -> Result<(), String>,
) -> Option<(i32, String)> {
    if let Some(refusal) = judge_amends(request, amends, &item) {
        return Some(refusal);
    }
    let mut noted = Vec::new();
    for a in amends {
        if let Err(e) = note(&a.survivor, &amended_by(request, &a.evidence)) {
            let done = if noted.is_empty() {
                "nothing".to_string()
            } else {
                noted.join(" ")
            };
            return Some((CANNOT_TELL, format!("cannot tell: {request} was left WORKING; the evidence could not be noted on {} (noted so far: {done}; run work done again): {e}", a.survivor)));
        }
        noted.push(a.survivor.as_str());
        crate::bd::record_event("spira_skuld_amendments_applied", "done");
    }
    None
}

fn skuld_draft_notes_refusal(bead_id: &str, notes: &::bead::Session) -> Option<(i32, String)> {
    let replaces = ::bead::replace_refusals(notes);
    if !replaces.is_empty() {
        return Some((REFUSED, format!("refused: work done: {bead_id} holds a replacement nothing would read.\n{}\nResend it with `work note` and run `work done` again", replaces.join("\n"))));
    }
    let amends = ::bead::amend_refusals(notes);
    if !amends.is_empty() {
        return Some((REFUSED, format!("refused: work done: {bead_id} holds an amendment that would move no evidence.\n{}\nResend it with `work note` and run `work done` again", amends.join("\n"))));
    }
    let owed = drafts::owed::refusals(notes);
    if !owed.is_empty() {
        return Some((REFUSED, format!("refused: work done: {bead_id} holds a step owed before filing that nothing would hold it for.\n{}\nResend it with `work note` and run `work done` again", owed.join("\n"))));
    }
    let mut found = ::bead::draft_depends_refusals(notes);
    found.extend(::bead::draft_trailer_refusals(notes));
    found.extend(::bead::draft_retires_refusals(notes));
    if found.is_empty() {
        return None;
    }
    Some((
        REFUSED,
        format!(
            "refused: work done: {bead_id} holds a draft the filer would refuse: a draft that deletes a detector, alarm, alert or sender needs a `Retires: <name>; replaced by <item id | draft N>` line for each (or `Retires: none`), {FORM_RULE} Move prose into Context, and nothing follows a draft's `Open:` line but a note of its own, which starts with a `### <name>` line. Resend the whole draft, or start a note meant as information with `### <name>`.\n{}\nFix the note with `work note` and run `work done` again",
            found.join("\n"),
            FORM_RULE = drafts::depends::FORM_RULE,
        ),
    ))
}

fn released_on_ask_history(bead_id: &str) -> bool {
    let argv = ["history", bead_id, "--machine", "bead"].map(String::from);
    let (0, out) = crate::plane::call(&argv) else {
        return true;
    };
    let Ok(serde_json::Value::Array(found)) = serde_json::from_str::<serde_json::Value>(&out)
    else {
        return true;
    };
    let history: Vec<(String, String)> = found
        .iter()
        .filter(|r| r.get("applied").and_then(serde_json::Value::as_bool) == Some(true))
        .map(|r| {
            (
                r.get("event")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                r.get("evidence")
                    .map(serde_json::Value::to_string)
                    .unwrap_or_default(),
            )
        })
        .collect();
    released_on_ask(&history)
}

/// True when an applied operator-question Hold is followed by a Release: the holder gave the
/// bead back on a question rather than finishing it.
fn released_on_ask(history: &[(String, String)]) -> bool {
    let mut asked = false;
    for (event, evidence) in history {
        match event.as_str() {
            "Hold" if evidence.contains("\"operator-question\"") => asked = true,
            "Release" if asked => return true,
            _ => {}
        }
    }
    false
}

/// The label groom-trigger.sh stamps on the beads it files; the groom label alone also
/// selects work beads, which a groom pass must never close.
const GROOM_TRIGGER_MARKER: &str = "groom-trigger";

/// Subject, default and body of the ask that gets an untriggered bead relabelled.
fn untriggered_groom_ask(bead_id: &str) -> (String, String, String) {
    let body = format!("## Question\n{bead_id} carries the groom label without the {GROOM_TRIGGER_MARKER} marker, so the groomer released it instead of closing it. Which builder persona should it be relabelled for?\n\n## Default\nrelabel {bead_id} for its builder\n");
    (
        "A groom-labelled bead is not a groom trigger".to_string(),
        "relabel for its builder".to_string(),
        body,
    )
}

fn release_untriggered_groom(bead_id: &str, actor: &str) -> (i32, String) {
    let (code, out) = crate::plane::apply(bead_id, actor, BeadEventKind::Release);
    if code != 0 {
        return (code, out);
    }
    let why = "claimed by the groom predicate but is not a groom trigger; relabel for its builder";
    let _ = crate::bd::note(bead_id, why);
    let (subject, default, body) = untriggered_groom_ask(bead_id);
    match crate::bd::ask_concierge(
        &format!("{actor} <{actor}@spira>"),
        &subject,
        &default,
        bead_id,
        &body,
    ) {
        Ok(_) => (
            REFUSED,
            format!("refused: work done: {why}; released, ask filed"),
        ),
        Err(e) => (
            REFUSED,
            format!("refused: work done: {why}; released, but filing the ask failed: {e}"),
        ),
    }
}

fn not_a_question(text: &str) -> Option<String> {
    (text.trim().is_empty() || text.starts_with("--"))
        .then(|| format!("{text:?} is not a question"))
}

const BLOCKED_USAGE: &str = "usage: work blocked \"<the question>\" --default \"<what you would do>\" --class <permissions|policy|destructive|design> --class-basis \"<why it is that class>\" --read \"<what was read and why it does not answer>\" | work blocked \"<the question>\" --default \"<what you would do>\" --to concierge";

/// The rule runes/source-check.md states under "A question you cannot settle".
const SOURCE_CHECK_NOT_THE_OPERATOR: &str = "the operator is not a source-check pass's recipient. When your recommended default keeps what the system does today, do not ask: take the default and record it as a `default` row. Any other question you cannot decide goes to the Concierge: use --to concierge, with no --class";

/// Whose mailbox a dwarf's question goes to: a decision is the operator's, running the loop is the Concierge's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AskTo {
    Operator,
    Concierge,
}

impl AskTo {
    fn parse(to: Option<&str>) -> Result<Self, String> {
        match to {
            None | Some("operator") => Ok(Self::Operator),
            Some("concierge") => Ok(Self::Concierge),
            Some(other) => Err(format!("--to {other:?} (want operator or concierge)")),
        }
    }

    /// Refused, not re-routed: the caller named (or defaulted to) a mailbox it may not use.
    fn refused_to(self, verb: &str, actor: &str) -> Result<Self, (i32, String)> {
        if actor == ::bead::source_check::RUNE && self == Self::Operator {
            return Err((
                REFUSED,
                format!("refused: work {verb}: {SOURCE_CHECK_NOT_THE_OPERATOR}"),
            ));
        }
        Ok(self)
    }

    fn mailbox(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Concierge => "concierge",
        }
    }
}

fn cmd_blocked(bead_id: &str, args: &[String]) -> (i32, String) {
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let Some(question) = args.first() else {
        return (CANNOT_TELL, "work blocked: missing \"<question>\"".into());
    };
    if let Some(e) = not_a_question(question) {
        return (CANNOT_TELL, format!("work blocked: {e}; {BLOCKED_USAGE}"));
    }
    let Some(default) = flag(args, "--default") else {
        return (
            CANNOT_TELL,
            format!("work blocked: --default <default> is required; {BLOCKED_USAGE}"),
        );
    };
    let given = |name: &str| args.iter().any(|a| a == name);
    let to = flag(args, "--to");
    if given("--to") && to.is_none() {
        return (
            CANNOT_TELL,
            format!("work blocked: --to needs a value; {BLOCKED_USAGE}"),
        );
    }
    let to = match AskTo::parse(to.as_deref()) {
        Ok(to) => to,
        Err(e) => return (CANNOT_TELL, format!("work blocked: {e}; {BLOCKED_USAGE}")),
    };
    let to = match to.refused_to("blocked", &actor) {
        Ok(to) => to,
        Err(refusal) => return refusal,
    };
    let from = format!("{actor} <{actor}@spira>");
    let sent = match to {
        AskTo::Concierge => {
            if given("--class") || given("--class-basis") || given("--read") {
                return (CANNOT_TELL, format!("work blocked: --class, --class-basis and --read are the operator's; a Concierge question takes none of them; {BLOCKED_USAGE}"));
            }
            crate::bd::ask_concierge(
                &from,
                question,
                &default,
                bead_id,
                &question_body(question, &default),
            )
        }
        AskTo::Operator => {
            let required = |name: &str| {
                flag(args, name)
                    .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                    .ok_or_else(|| {
                        (
                            CANNOT_TELL,
                            format!("work blocked: {name} is required; {BLOCKED_USAGE}"),
                        )
                    })
            };
            let (class, class_basis, read) = match (
                required("--class"),
                required("--class-basis"),
                required("--read"),
            ) {
                (Ok(c), Ok(b), Ok(r)) => (c, b, r),
                (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => return e,
            };
            crate::bd::ask_operator_classed(
                &from,
                question,
                &default,
                Some(&class),
                bead_id,
                &blocked_ask_body(question, &default, &class_basis, &read),
            )
        }
    };
    if let Err(e) = sent {
        return (REFUSED, format!("refused: work blocked: the question could not be delivered, so no hold was applied: {e}"));
    }
    let hold = BeadEventKind::Hold {
        kind: HoldKind::Ask,
        cause: HoldCause::OperatorQuestion,
        detail: Some(question.clone()),
    };
    match apply_ask_hold(bead_id, &actor, hold) {
        (0, _) => (0, format!("ask filed; hold applied for {bead_id}")),
        (code, e) => (code, format!("the question WAS delivered (do not ask again), but the ask hold on {bead_id} was not applied: {e}")),
    }
}

/// `work sheet -`: Skuld's one answer. Ready hands this same item to the builders, with the
/// sheet kept on it; a question holds it for whoever filed it; no ends it.
fn cmd_sheet(bead_id: &str, args: &[String]) -> (i32, String) {
    let cannot = |e: String| (CANNOT_TELL, format!("cannot tell: work sheet: {e}"));
    let refused = |e: String| (REFUSED, format!("refused: work sheet: {e}"));
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let Some(text) = split_reserved(args).stdin else {
        return cannot("usage: work sheet - (the sheet on stdin)".into());
    };
    let sheet = match ::bead::sheet::parse(&text) {
        Ok(s) => s,
        Err(e) => return refused(format!("{e}\n\n{}", ::bead::sheet::FORM)),
    };
    let issue = match crate::bd::github_ref(bead_id) {
        Ok(i) => i,
        Err(e) => return cannot(e),
    };
    let set = format!("{}={}", ::bead::sheet::KEY, sheet.text);
    match sheet.verdict {
        ::bead::sheet::Verdict::Ready => {
            let waits = match waits_on(bead_id, issue.as_deref(), &sheet.waits_for) {
                Ok(w) => w,
                Err(e) => return refused(e),
            };
            for on in &waits {
                if let Err(e) = crate::bd::add_blocker(bead_id, on) {
                    return cannot(e);
                }
            }
            let (from, to) = match (
                spira_config::process::cfg("SPIRA_SKULD_LABEL"),
                spira_config::process::cfg("SPIRA_PLAN_LABEL"),
            ) {
                (Ok(f), Ok(t)) => (f, t),
                (Err(e), _) | (_, Err(e)) => return cannot(e),
            };
            let priority = sheet.priority.to_string();
            let handed = crate::bd::content_write(
                &[
                    "update",
                    bead_id,
                    "--set-metadata",
                    &set,
                    "--priority",
                    &priority,
                    "--remove-label",
                    &from,
                    "--add-label",
                    &to,
                ],
                "",
            );
            if let Err(e) = handed {
                return cannot(e);
            }
            match crate::plane::apply(bead_id, &actor, BeadEventKind::Release) {
                (0, _) => (0, format!("{bead_id} is with the builders")),
                failed => failed,
            }
        }
        ::bead::sheet::Verdict::Question => {
            let home = spira_config::process::cfg("SPIRA_REPO_HOME_NAME").unwrap_or_default();
            let repo = match crate::bd::repo_label(bead_id) {
                Ok(r) => r.unwrap_or_default(),
                Err(e) => return cannot(e),
            };
            if let Err(e) = crate::bd::content_write(&["update", bead_id, "--set-metadata", &set], "") {
                return cannot(e);
            }
            let subject = match crate::bd::title(bead_id) {
                Ok(t) => t.unwrap_or_else(|| bead_id.to_string()),
                Err(e) => return cannot(e),
            };
            let from = format!("{actor} <{actor}@spira>");
            let default = "the answer picked in the question";
            // Whoever filed it answers: the operator for an issue, and for anything in Spira itself.
            let sent = if issue.is_some() || repo == home {
                crate::bd::ask_operator_classed(
                    &from,
                    &subject,
                    default,
                    Some("design"),
                    bead_id,
                    &blocked_ask_body(
                        &sheet.said,
                        default,
                        "two builders would build different things from the request as written",
                        "the request and everything it links to",
                    ),
                )
            } else {
                crate::bd::ask_concierge(&from, &subject, default, bead_id, &question_body(&sheet.said, default))
            };
            if let Err(e) = sent {
                return refused(format!("the question could not be delivered, so no hold was applied: {e}"));
            }
            let hold = BeadEventKind::Hold {
                kind: HoldKind::Ask,
                cause: HoldCause::OperatorQuestion,
                detail: Some(sheet.said.clone()),
            };
            match apply_ask_hold(bead_id, &actor, hold) {
                (0, _) => (0, format!("asked; {bead_id} waits for the answer")),
                (code, e) => (code, format!("the question WAS delivered (do not ask again), but the hold on {bead_id} was not applied: {e}")),
            }
        }
        ::bead::sheet::Verdict::No => {
            if issue.is_some() {
                return refused("this request is the operator's own issue; ask a question instead".into());
            }
            if let Err(e) = crate::bd::content_write(&["update", bead_id, "--set-metadata", &set], "") {
                return cannot(e);
            }
            match crate::plane::apply(bead_id, &actor, BeadEventKind::Retire { why: sheet.said.clone() }) {
                (0, _) => (0, format!("{bead_id} is closed: {}", sheet.said)),
                failed => failed,
            }
        }
    }
}

/// The items `named` stands for: an id as it is, and `#n` as every item of that issue in the
/// repository of `issue`.
fn waits_on(bead_id: &str, issue: Option<&str>, named: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for n in named {
        let found = match n.strip_prefix('#') {
            None => vec![n.clone()],
            Some(number) => {
                let slug = issue
                    .and_then(|i| i.rsplit_once('#'))
                    .map(|(slug, _)| slug)
                    .ok_or_else(|| format!("{n}: this request is not an issue, so name the item by its id"))?;
                crate::bd::of_issue(&format!("{slug}#{number}"))?
            }
        };
        if found.is_empty() {
            return Err(format!("{n}: no item carries that issue yet, so nothing can wait for it"));
        }
        out.extend(found.into_iter().filter(|id| id != bead_id));
    }
    Ok(out)
}

/// The sections mail's "question" kind requires filled.
fn question_body(question: &str, default: &str) -> String {
    format!("## Question\n{question}\n\n## Default\n{default}\n")
}

fn blocked_ask_body(question: &str, default: &str, class_basis: &str, read: &str) -> String {
    format!(
        "{}\n## Class basis\n{class_basis}\n\n## What was read\n{read}\n",
        question_body(question, default)
    )
}

/// A hold write whose reply was lost may still have applied: read the row back before
/// reporting it failed, so a timed-out write never reads as an absent hold.
fn apply_ask_hold(bead_id: &str, actor: &str, hold: BeadEventKind) -> (i32, String) {
    let out = crate::plane::apply(bead_id, actor, hold);
    if out.0 != 0
        && matches!(crate::plane::bead(bead_id), Ok(Some(r)) if r.holds.contains(&HoldKind::Ask))
    {
        return (0, String::new());
    }
    out
}

/// A child's repo is always named by the caller, never inherited from the parent: a child's
/// work often lives in a different repository than the bead it was split from.
fn child_repo(args: &[String]) -> Result<String, String> {
    match flag(args, "--repo") {
        Some(r) if !r.trim().is_empty() && !r.starts_with('-') => Ok(r),
        _ => Err("--repo <name> is required: the child's repository is not inherited from the parent; name the repo its work lives in".into()),
    }
}

fn cmd_file(bead_id: &str, args: &[String], verb: &str) -> (i32, String) {
    let Some(title) = args.first() else {
        return (CANNOT_TELL, format!("work {verb}: missing <title>"));
    };
    let after_landing = args.iter().any(|a| a == "--after-landing");
    let prerequisite = args.iter().any(|a| a == "--prerequisite");
    if prerequisite && verb != "split" {
        return (REFUSED, format!("refused: work {verb}: --prerequisite is a split's flag; use `work split --prerequisite` for a piece your bead must wait on"));
    }
    if prerequisite && after_landing {
        return (REFUSED, format!("refused: work {verb}: --prerequisite and --after-landing contradict each other: --after-landing makes the new bead wait, --prerequisite makes your bead wait; pass one"));
    }
    let rank = match followup_rank(verb, &split_reserved(args).args, crate::cutover::row_prefix) {
        Ok(r) => r,
        Err(why) => return why,
    };
    let Some(filer) = flag(args, "--for") else {
        return (
            CANNOT_TELL,
            format!("work {verb}: --for <persona> is required"),
        );
    };
    let persona = match filed_as(verb, &filer) {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    let repo = match child_repo(args) {
        Ok(r) => r,
        Err(e) => return (CANNOT_TELL, format!("refused: work {verb}: {e}")),
    };
    if prerequisite {
        let read = spira_config::resolve::locate_home_for_process()
            .and_then(|home| Ok((home, spira_config::process::cfg("SPIRA_INCIDENT_LABEL")?)));
        let (home, incident) = match read {
            Ok(r) => r,
            Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
        };
        if let Some(why) = incident_lane_refusal(
            &persona,
            &spira_config::runes::rune_get(&home, &persona, "RUNE_LABELS", ""),
            &incident,
        ) {
            return (REFUSED, why);
        }
    }
    let actor = flag(args, "--actor").unwrap_or_default();
    let body = split_reserved(args).stdin;
    let given = flag(args, "--issue");
    let no_issue = args.iter().any(|a| a == "--no-issue");
    let reads_bound = verb == "split" || (given.is_none() && lane_requires_skuld(&persona));
    let bound_ref = match reads_bound
        .then(|| crate::bd::external_ref_of(bead_id))
        .transpose()
    {
        Ok(r) => r.flatten(),
        Err(e) => {
            return (
                CANNOT_TELL,
                format!(
                    "cannot tell: work {verb}: reading {bead_id}'s issue: {e}; nothing was filed"
                ),
            )
        }
    };
    let stated = match issue_stated(verb, given.as_deref(), no_issue, bound_ref.as_deref()) {
        Ok(s) => s,
        Err(why) => return (REFUSED, why),
    };
    let register = |new_id: &str| {
        crate::plane::call(&[
            s("create-bead"),
            new_id.to_string(),
            s("--ready"),
            s("--repo"),
            repo.clone(),
        ])
    };
    let filing = Filing {
        verb,
        actor: &actor,
        title,
        persona: &persona,
        repo: &repo,
        bound: bead_id,
        after_landing,
        prerequisite,
        body: body.as_deref(),
        priority: rank.as_ref().map(|r| r.priority),
        statement: rank.as_ref().and_then(|r| r.statement.as_deref()),
        issue: piece_issue(stated.piece.as_deref(), no_issue),
        review_issue: stated.review.as_deref(),
    };
    let file =
        |f: &Filing, parent: Option<&str>, considered: Option<&str>, came_from: Option<&str>| {
            crate::bd::file_child(
                f.title,
                f.persona,
                f.repo,
                parent,
                f.body,
                considered,
                f.priority.map(|p| p.to_string()).as_deref(),
                f.issue,
                came_from,
                false,
            )
        };
    let note = |id: &str, text: &str| crate::bd::note(id, text).map(|_| ());
    let filed = file_and_bind(
        &filing,
        file,
        note,
        register,
        crate::bd::label_add,
        crate::bd::add_blocker,
    );
    let priority = filing.priority.map(|p| p.to_string());
    review_filed(
        &filing,
        filed,
        || lane_requires_skuld(&persona),
        |t, b, issue| {
            crate::bd::file_child(
                t,
                SKULD_PERSONA,
                &repo,
                None,
                Some(b),
                None,
                priority.as_deref(),
                issue.map_or(crate::bd::Issue::Absent, crate::bd::Issue::Named),
                None,
                false,
            )
        },
        crate::bd::add_blocker,
    )
}

/// Sends a successful filing to Skuld review when its lane requires one.
fn review_filed(
    f: &Filing,
    filed: (i32, String),
    requires_skuld: impl FnOnce() -> bool,
    file: impl FnOnce(&str, &str, Option<&str>) -> Result<String, String>,
    wait: impl FnOnce(&str, &str) -> Result<(), String>,
) -> (i32, String) {
    if filed.0 != 0 || !requires_skuld() {
        return filed;
    }
    review_followup(f, &filed.1, file, wait)
}

/// What a `file-followup` files at, and the filer's reason when it names one.
#[derive(Debug, PartialEq, Eq)]
struct Rank {
    priority: i64,
    statement: Option<String>,
}

const FOLLOWUP_PRIORITY: i64 = 3;
const STATED_PRIORITY: i64 = 2;

/// `None` for any other verb: a `split` files at the store's default.
fn followup_rank(
    verb: &str,
    args: &[String],
    prefix: impl FnOnce() -> Result<String, String>,
) -> Result<Option<Rank>, (i32, String)> {
    if verb != "file-followup" {
        return Ok(None);
    }
    let refuse = |why: String| {
        Err((
            REFUSED,
            format!("refused: work file-followup: {why}; nothing was filed"),
        ))
    };
    let value = |name: &str| match args.iter().position(|a| a == name) {
        None => Ok(None),
        Some(i) => match args.get(i + 1).map(|v| v.trim()) {
            Some(v) if !v.is_empty() && !v.starts_with("--") => Ok(Some(v.to_string())),
            _ => Err((
                REFUSED,
                format!("refused: work file-followup: {name} needs a value; nothing was filed"),
            )),
        },
    };
    let (blocks, defect) = (value("--blocks")?, value("--defect")?);
    if let Some(b) = &blocks {
        let prefix = prefix().map_err(|e| {
            (
                CANNOT_TELL,
                format!("cannot tell: work file-followup: {e}; nothing was filed"),
            )
        })?;
        let names_a_bead = b
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
            .any(|w| is_bead_id(&prefix, w.trim_end_matches('.')));
        if !names_a_bead {
            return refuse(format!(
                "--blocks {b:?} names no bead id; name the work it blocks"
            ));
        }
    }
    let said: Vec<String> = [("blocks", blocks), ("defect", defect)]
        .into_iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k}: {v}")))
        .collect();
    let statement = (!said.is_empty()).then(|| said.join("; "));
    let priority = match value("--priority")? {
        None if statement.is_some() => STATED_PRIORITY,
        None => FOLLOWUP_PRIORITY,
        Some(arg) => match ::bead::parse_priority_arg(&arg) {
            Some(p) => p,
            None => return refuse(format!("--priority takes 0..4 (or P0..P4), not {arg:?}")),
        },
    };
    if priority < FOLLOWUP_PRIORITY && statement.is_none() {
        return refuse(format!("P{priority} needs --blocks \"<the work it blocks>\" or --defect \"<what is broken for a user now>\"; without one the item files at P{FOLLOWUP_PRIORITY}"));
    }
    Ok(Some(Rank {
        priority,
        statement,
    }))
}

/// Notes the filer's statement on the new item: a Skuld draft replaces the body and keeps the notes.
fn record_statement(
    f: &Filing,
    new_id: &str,
    note: impl FnOnce(&str, &str) -> Result<(), String>,
) -> Result<(), String> {
    let (Some(priority), Some(statement)) = (f.priority, f.statement) else {
        return Ok(());
    };
    let text = format!(
        "Filed at P{priority} by {} from {}: {statement}",
        f.actor, f.bound
    );
    note(new_id, &text).map_err(|e| format!("{new_id} was filed but its statement was not recorded (do not file it again; note it with: {text}): {e}"))
}

/// The store refuses a blocks edge onto an incident, and would do so only after the piece is filed.
fn incident_lane_refusal(persona: &str, lane: &str, incident: &str) -> Option<String> {
    let in_lane = !incident.is_empty() && lane.split(',').any(|l| l.trim() == incident);
    in_lane.then(|| format!("refused: work split: --prerequisite files into the {persona} lane, which carries the {incident} label, and nothing may wait on an incident; nothing was filed. Record the piece with `work note` and hold your bead for it with `work blocked`"))
}

const SKULD_PERSONA: &str = "skuld";

fn lane_requires_skuld(persona: &str) -> bool {
    match spira_config::resolve::locate_home_for_process() {
        Ok(home) => lane_requires_skuld_in(std::path::Path::new(&home), persona),
        Err(_) => false,
    }
}

fn lane_requires_skuld_in(home: &std::path::Path, persona: &str) -> bool {
    spira_config::runes::rune_get(home, persona, "RUNE_REQUIRES_SKULD", "") == "1"
}

/// Files the Skuld request that reviews `followup` (a follow-up or a split piece) and makes it
/// wait on it. The first line of the answer stays its id.
fn review_followup(
    f: &Filing,
    followup: &str,
    file: impl FnOnce(&str, &str, Option<&str>) -> Result<String, String>,
    wait: impl FnOnce(&str, &str) -> Result<(), String>,
) -> (i32, String) {
    let request_title = format!("Draft {followup}: {}", f.title);
    let request_body = ::bead::review_request_body(
        f.verb,
        followup,
        f.title,
        f.repo,
        f.actor,
        f.bound,
        f.body.unwrap_or(""),
        (f.priority, f.statement),
    );
    let request = match file(&request_title, &request_body, f.review_issue) {
        Ok(r) => r,
        Err(e) => return (CANNOT_TELL, format!("{followup} was filed but its Skuld review could not be filed (do not file it again; file the review and make {followup} wait on it): {e}")),
    };
    if let Err(e) = wait(followup, &request) {
        return (CANNOT_TELL, format!("{followup} was filed and so was its Skuld review {request}, but {followup} could not be made to wait on it (do not file it again; add the dependency): {e}"));
    }
    crate::bd::record_event("spira_skuld_reviews_filed", f.verb);
    (0, format!("{followup}\n{request} is the Skuld review of {followup}; {followup} waits on it and cannot be claimed until it is done"))
}

struct Filing<'a> {
    verb: &'a str,
    actor: &'a str,
    title: &'a str,
    persona: &'a str,
    repo: &'a str,
    bound: &'a str,
    after_landing: bool,
    prerequisite: bool,
    body: Option<&'a str>,
    priority: Option<i64>,
    statement: Option<&'a str>,
    /// What the filed bead says of its GitHub issue.
    issue: crate::bd::Issue<'a>,
    /// The issue its Skuld review request states; none is `--no-issue`.
    review_issue: Option<&'a str>,
}

/// The references a `file-followup` or `split` files with: the bead's own, and its review's.
#[derive(Debug, PartialEq, Eq)]
struct Stated {
    piece: Option<String>,
    review: Option<String>,
}

const GITHUB_REF: &str = "github:";

/// What the filed bead is told of its issue: the reference it carries, else `--no-issue` when given.
fn piece_issue(piece: Option<&str>, no_issue: bool) -> crate::bd::Issue<'_> {
    match (piece, no_issue) {
        (Some(r), _) => crate::bd::Issue::Named(r),
        (None, true) => crate::bd::Issue::Absent,
        (None, false) => crate::bd::Issue::Unstated,
    }
}

/// What `--issue`/`--no-issue` and the bound bead's reference make of a filing. A split piece
/// carries its split bead's reference; a follow-up carries only the one it is given.
fn issue_stated(
    verb: &str,
    issue: Option<&str>,
    no_issue: bool,
    bound_ref: Option<&str>,
) -> Result<Stated, String> {
    let refuse = |why: String| Err(format!("refused: work {verb}: {why}; nothing was filed"));
    if let Some(r) = issue {
        if let Err(why) = ::bead::issue_ref(r) {
            return refuse(why);
        }
        if no_issue {
            return refuse(format!(
                "--issue {r} and --no-issue contradict each other; give one"
            ));
        }
    }
    let held = bound_ref.filter(|r| r.starts_with(GITHUB_REF));
    if verb == "split" {
        if let Some(held) = held {
            if let Some(r) = issue.filter(|r| *r != held) {
                return refuse(format!("--issue {r} names a different issue than your bead's {held}; a piece carries its split bead's issue"));
            }
            if no_issue {
                return refuse(format!(
                    "--no-issue contradicts your bead's issue {held}; the piece carries it"
                ));
            }
        }
        let piece = issue.or(held).map(str::to_string);
        return Ok(Stated {
            review: piece.clone(),
            piece,
        });
    }
    Ok(Stated {
        piece: issue.map(str::to_string),
        review: issue.or(held).map(str::to_string),
    })
}

/// A pilgrim files what its walk found; a defect against a repo that does not meet the landing
/// contract is exactly what must be queued, so the broker states the reason the guard asks for.
const PILGRIM_CONTRACT_REASON: &str =
    "filed from a pilgrimage: the defect is the finding, whatever state the repo is in";

/// One side of a filing's blocks edge: the new bead has no id until it is filed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Bound,
    New,
}

/// How a filing is tied to the bound bead. `edge` is `(blocked, blocker)`.
#[derive(Debug, PartialEq, Eq)]
struct Binding<'a> {
    parent: Option<&'a str>,
    /// The item a prerequisite was split out of: it has no parent to say so.
    came_from: Option<&'a str>,
    split_label: bool,
    edge: Option<(End, End)>,
}

/// The store refuses a bead blocked by its own descendant, so a filing with a blocks edge to or
/// from the bound bead is filed unparented.
fn binding<'a>(f: &Filing<'a>) -> Binding<'a> {
    let edge = if f.after_landing {
        Some((End::New, End::Bound))
    } else if f.prerequisite {
        Some((End::Bound, End::New))
    } else {
        blocking_edge(f.verb, f.actor, End::Bound, End::New)
    };
    let parent = edge.is_none().then_some(f.bound);
    Binding {
        parent,
        came_from: f.prerequisite.then_some(f.bound),
        split_label: parent.is_some() && f.verb == "split",
        edge,
    }
}

fn file_and_bind(
    f: &Filing,
    file: impl FnOnce(&Filing, Option<&str>, Option<&str>, Option<&str>) -> Result<String, String>,
    note: impl FnOnce(&str, &str) -> Result<(), String>,
    register: impl FnOnce(&str) -> (i32, String),
    label: impl FnOnce(&str, &str) -> Result<(), String>,
    block: impl FnOnce(&str, &str) -> Result<(), String>,
) -> (i32, String) {
    let tie = binding(f);
    let pilgrim = blocking_edge(f.verb, f.actor, End::Bound, End::New).is_some();
    let new_id = match file(
        f,
        tie.parent,
        pilgrim.then_some(PILGRIM_CONTRACT_REASON),
        tie.came_from,
    ) {
        Ok(id) => id,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    let unrecorded = record_statement(f, &new_id, note).err();
    let bound = bind_filed(f, tie, new_id, register, label, block);
    match unrecorded {
        None => bound,
        Some(why) => (CANNOT_TELL, format!("{}\n{why}", bound.1)),
    }
}

/// Registers a new item and ties it to the bound bead.
fn bind_filed(
    f: &Filing,
    tie: Binding,
    new_id: String,
    register: impl FnOnce(&str) -> (i32, String),
    label: impl FnOnce(&str, &str) -> Result<(), String>,
    block: impl FnOnce(&str, &str) -> Result<(), String>,
) -> (i32, String) {
    let bead_id = f.bound;
    let (code, e) = register(&new_id);
    if code != 0 {
        return (CANNOT_TELL, format!("LIFECYCLE: {new_id} was filed but has NO lifecycle row and cannot be claimed (do not file it again): {e}"));
    }
    if tie.split_label {
        if let Err(e) = label(&new_id, spira_config::nonwork::SPLIT_LABEL) {
            return (CANNOT_TELL, format!("{new_id} was filed but could not be marked a split child, so it would be claimable before {bead_id} lands (do not file it again; add the label {}): {e}", spira_config::nonwork::SPLIT_LABEL));
        }
    }
    if let Some((blocked, blocker)) = tie.edge {
        let id = |end| match end {
            End::Bound => bead_id,
            End::New => new_id.as_str(),
        };
        if let Err(e) = block(id(blocked), id(blocker)) {
            let failed = match blocked {
                End::New => format!("could not be made to wait on {bead_id}"),
                End::Bound => format!("{bead_id} could not be made to wait on it"),
            };
            return (CANNOT_TELL, format!("{new_id} was filed but {failed} (do not file it again; add the dependency): {e}"));
        }
    }
    (0, new_id)
}

/// A pilgrimage is called again only when its defects land, so a pilgrim's filing blocks the bound
/// bead on the new one: `(blocked, blocker)`.
fn blocking_edge<T>(verb: &str, actor: &str, bound: T, new_id: T) -> Option<(T, T)> {
    (verb == "file-followup" && actor == "pilgrim").then_some((bound, new_id))
}

/// The persona a filing takes its partition from: a `file-followup` goes to the lane its filer's
/// rune names, so a defect lands where it can be built; a `split` stays in its own lane.
fn filed_as(verb: &str, filer: &str) -> Result<String, String> {
    if verb != "file-followup" {
        return Ok(filer.to_string());
    }
    let home = spira_config::resolve::locate_home_for_process()?;
    spira_config::runes::followup_persona_in(&spira_config::runes::runes_dir(&home), filer)
}

/// The tips a submit's branch rules subtract: the recorded stack's prerequisites' current tips. A
/// stack naming a tip its prerequisite no longer stands behind is refused.
fn stack_evidence(
    bead_id: &str,
    row: &bead::LifecycleRow,
    read: &dyn Fn(&str) -> Result<Option<bead::LifecycleRow>, String>,
) -> Result<Vec<String>, (i32, String)> {
    if row.stack.is_empty() {
        return Ok(Vec::new());
    }
    let mut prereqs = Vec::new();
    for id in row.stack.keys() {
        match read(id) {
            Ok(found) => prereqs.extend(found),
            Err(e) => return Err((CANNOT_TELL, format!("cannot tell: {e}"))),
        }
    }
    if let Some(lifecycle::Refusal::StackStale { prereqs: stale }) =
        bead::submit_refusal_for_stale_stack(row, &prereqs)
    {
        return Err((REFUSED, base_withdrawn_refusal(bead_id, &stale)));
    }
    Ok(prereqs.iter().filter_map(|p| p.tip.clone()).collect())
}

fn base_withdrawn_refusal(bead_id: &str, stale: &[String]) -> String {
    let fix = stale
        .iter()
        .map(|p| format!("`work stack-on {p}` follows its current tip once it has resubmitted"))
        .collect::<Vec<_>>()
        .join("; ");
    format!("refused: base_withdrawn on {} — the stack {bead_id} recorded names a tip it no longer stands behind; {fix}, or rebase {bead_id} onto the landing ref", stale.join(", "))
}

/// One deeper than the deepest prerequisite; 0 with none.
fn depth_over(prereq_depths: impl IntoIterator<Item = u32>) -> u32 {
    prereq_depths
        .into_iter()
        .max()
        .map_or(0, |deepest| deepest + 1)
}

/// The stack a WORKING row has after adopting `sibling` at its current tip, and its depth: the
/// recorded stack with the sibling's entry set, one deeper than the deepest prerequisite in it.
/// Refused when the sibling cannot be stacked on or the depth passes `max`.
fn stack_after_adopting(
    row: &bead::LifecycleRow,
    own_repo: Option<&str>,
    sibling: &bead::LifecycleRow,
    sibling_repo: Option<&str>,
    depth_of: &dyn Fn(&str) -> Option<u32>,
    max: u32,
) -> Result<(bead::Stack, u32), (i32, String)> {
    if let Some(lifecycle::Refusal::StackTarget { prereq, why }) =
        bead::stack_target_refusal(sibling, sibling_repo, own_repo)
    {
        return Err((REFUSED, format!("refused: work stack-on: {prereq}: {why}")));
    }
    let Some(tip) = sibling.tip.clone() else {
        return Err((
            REFUSED,
            format!(
                "refused: work stack-on: {} has no tip to stack on",
                sibling.bead_id
            ),
        ));
    };
    let mut stack = row.stack.clone();
    stack.insert(sibling.bead_id.clone(), tip);
    let mut depths = Vec::new();
    for id in stack.keys() {
        match if *id == sibling.bead_id { Some(sibling.stack_depth) } else { depth_of(id) } {
            Some(d) => depths.push(d),
            None => return Err((CANNOT_TELL, format!("cannot tell: work stack-on: the row of {id}, already in the stack, is unreadable"))),
        }
    }
    let depth = depth_over(depths);
    if depth > max {
        return Err((REFUSED, format!("refused: work stack-on: the stack would be {depth} deep and the cap is {max}; wait for {} to land, or finish this item unstacked", sibling.bead_id)));
    }
    Ok((stack, depth))
}

/// `work stack-on <sibling-id>`: continue on top of a sibling that has submitted. Without `--tip`
/// it judges the sibling and answers `stack-on-tip <sha>` for the client to merge into the
/// branch; with `--tip <sha>` (the tip the client merged) it records the stack on the row.
fn cmd_stack_on(prefix: &str, bead_id: &str, args: &[String]) -> (i32, String) {
    const USAGE: &str = "usage: work stack-on <sibling-id>";
    let sibling = match args.first() {
        Some(id) if is_bead_id(prefix, id) && id != bead_id => id.clone(),
        Some(other) => {
            return (
                REFUSED,
                format!("refused: work stack-on: {other:?} is not another bead's id; {USAGE}"),
            )
        }
        None => {
            return (
                CANNOT_TELL,
                format!("work stack-on: missing <sibling-id>; {USAGE}"),
            )
        }
    };
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let read = |id: &str| match crate::plane::bead(id) {
        Ok(Some(r)) => Ok((r, crate::plane::repo(id).ok().flatten())),
        Ok(None) => Err((
            REFUSED,
            format!("refused: work stack-on: {id} has no lifecycle row"),
        )),
        Err(e) => Err((CANNOT_TELL, format!("cannot tell: {e:?}"))),
    };
    let ((row, own_repo), (sib_row, sib_repo)) = match (read(bead_id), read(&sibling)) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return e,
    };
    if row.state != bead::BeadState::Working {
        return (
            REFUSED,
            format!(
                "refused: work stack-on: {bead_id} is {}; only a WORKING item adopts a stack",
                row.state.as_str()
            ),
        );
    }
    let max = match <crate::control::claimable::Pinned<crate::control::claimable::Live> as crate::control::claimable::Inputs>::config(&crate::control::claimable::LIVE) {
        Ok(c) => c.stack_max,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: work stack-on: {e}")),
    };
    let depth_of = |id: &str| crate::plane::bead(id).ok().flatten().map(|r| r.stack_depth);
    let (stack, depth) = match stack_after_adopting(
        &row,
        own_repo.as_deref(),
        &sib_row,
        sib_repo.as_deref(),
        &depth_of,
        max,
    ) {
        Ok(planned) => planned,
        Err(refusal) => return refusal,
    };
    let sibling_tip = stack[&sibling].clone();
    let Some(merged) = flag(args, "--tip") else {
        return (0, format!("stack-on-tip {sibling_tip}\n"));
    };
    if merged != sibling_tip {
        return (REFUSED, format!("refused: work stack-on: {sibling} is at {sibling_tip}, not {merged}; its tip moved while you merged — run `work stack-on {sibling}` again"));
    }
    if let Some(refusal) = unmerged_refusal(bead_id, &sibling, &sibling_tip) {
        return refusal;
    }
    let event = BeadEventKind::StackOn {
        stack,
        stack_depth: depth,
        stack_max_depth: max,
    };
    let (code, out) = crate::plane::apply(bead_id, &actor, event);
    if code != 0 {
        return (code, format!("refused: work stack-on: {}", out.trim()));
    }
    (
        0,
        format!("{bead_id} is stacked on {sibling} at {sibling_tip} (depth {depth})\n"),
    )
}

/// The refusal for a branch that does not hold the sibling's tip, or `None` when it does.
fn unmerged_refusal(bead_id: &str, sibling: &str, tip: &str) -> Option<(i32, String)> {
    let repo = match submit_repo(bead_id) {
        Ok(r) => r,
        Err(refusal) => return Some(refusal),
    };
    let (root, _) = landing_checkout(&repo)?;
    let branch = format!("refs/heads/spira/{bead_id}");
    match crate::git_evidence::git_code_output(std::path::Path::new(&root), &["merge-base", "--is-ancestor", tip, &branch]) {
        (0, _) => None,
        (1, _) => Some((REFUSED, format!("refused: work stack-on: {branch} does not hold {sibling}'s tip {tip}; merge it, commit, and run `work stack-on {sibling}` again"))),
        (_, e) => Some((CANNOT_TELL, format!("cannot tell: work stack-on: reading {branch}: {e}"))),
    }
}

fn cmd_superseded_by(prefix: &str, bead_id: &str, args: &[String]) -> (i32, String) {
    let actor = match require_actor(args) {
        Ok(a) => a,
        Err(e) => return e,
    };
    let successor = match args.first() {
        Some(id) if is_bead_id(prefix, id) && id != bead_id => id.clone(),
        Some(other) => return (REFUSED, format!("refused: work superseded-by: {other:?} is not another bead's id; nothing was held or asked. Usage: work superseded-by <successor-id>")),
        None => return (CANNOT_TELL, "work superseded-by: missing <successor-id>".into()),
    };
    let successor_title = match crate::bd::title(&successor) {
        Ok(Some(t)) => t,
        Ok(None) => return (REFUSED, format!("refused: work superseded-by: no bead {successor} exists; nothing was held or asked")),
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    // No fallback to asking: a LANDED successor's ask is one nobody may close but the operator.
    let successor_row = match crate::plane::bead(&successor) {
        Ok(r) => r,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: work superseded-by: the successor's lifecycle row is unreadable; nothing was held or asked: {e:?}")),
    };
    if !supersede_needs_ask(successor_row.as_ref()) {
        return hold_for_the_supersede_duty(bead_id, &actor, &successor);
    }
    let own_title = crate::bd::title(bead_id).ok().flatten().unwrap_or_default();
    let landing = landing_commit(&successor);
    let subject = format!("Retire as superseded by {successor}?");
    let default = format!("supersede {bead_id} by {successor}");
    let body = supersede_ask_body(
        bead_id,
        &own_title,
        &successor,
        &successor_title,
        landing.as_deref(),
    );
    if let Err(e) = crate::bd::ask_operator_classed(
        &format!("{actor} <{actor}@spira>"),
        &subject,
        &default,
        Some(SUPERSEDE_CLASS),
        bead_id,
        &body,
    ) {
        return (REFUSED, format!("refused: work superseded-by: the confirmation ask could not be delivered, so no hold was applied: {e}"));
    }
    // Not BeadEventKind::Supersede: that terminal transition is the confirmation, never the
    // dwarf's request.
    let hold = BeadEventKind::Hold {
        kind: HoldKind::Manual,
        cause: HoldCause::SupersedeRequest,
        detail: Some(successor.clone()),
    };
    let (code, out) = crate::plane::apply(bead_id, &actor, hold);
    let recorded = matches!(crate::plane::bead(bead_id), Ok(Some(r)) if r.holds.contains(&HoldKind::Manual) && r.reason.as_deref() == Some(successor.as_str()));
    match (code, recorded) {
        (0, true) => (0, format!("supersede ask filed; hold applied for {bead_id}")),
        (0, false) => (CANNOT_TELL, format!("the supersede ask WAS delivered (do not ask again), but no hold was applied to {bead_id}: the store does not list it")),
        (code, _) => (code, format!("the supersede ask WAS delivered (do not ask again), but the hold on {bead_id} was not applied: {out}")),
    }
}

const SUPERSEDE_CLASS: &str = "policy";

/// The supersede duty confirms a LANDED successor itself and refuses any other.
fn supersede_needs_ask(successor: Option<&bead::LifecycleRow>) -> bool {
    !successor.is_some_and(|r| r.state == bead::BeadState::Landed)
}

fn hold_for_the_supersede_duty(bead_id: &str, actor: &str, successor: &str) -> (i32, String) {
    let hold = BeadEventKind::Hold {
        kind: HoldKind::Manual,
        cause: HoldCause::SupersedeRequest,
        detail: Some(successor.to_string()),
    };
    let (code, out) = crate::plane::apply(bead_id, actor, hold);
    let recorded = matches!(crate::plane::bead(bead_id), Ok(Some(r)) if r.holds.contains(&HoldKind::Manual) && r.reason.as_deref() == Some(successor));
    match (code, recorded) {
        (0, true) => (0, format!("successor {successor} is LANDED: hold applied for {bead_id}; the supersede duty confirms it, no ask raised")),
        (0, false) => (CANNOT_TELL, format!("no ask was raised, and no hold was applied to {bead_id}: the store does not list it")),
        (code, _) => (code, format!("no ask was raised, and the hold on {bead_id} was not applied: {out}")),
    }
}

/// Mail lint refuses a body line that names a bead without saying what the work is, so every
/// id rides beside its title and, for the successor, where it landed.
fn supersede_ask_body(
    bead_id: &str,
    own_title: &str,
    successor: &str,
    successor_title: &str,
    landing: Option<&str>,
) -> String {
    let landed = match landing {
        Some(l) => format!("It landed in commit {l}."),
        None => {
            "No landing commit naming it was found on its repository's landing ref.".to_string()
        }
    };
    format!(
        "## Question\n\
         Should {bead_id} (\"{own_title}\") be retired as superseded by {successor} (\"{successor_title}\")?\n\
         The successor {successor} is \"{successor_title}\". {landed}\n\n\
         ## Default\n\
         Confirm the supersede: the bead's work already landed under its successor.\n\n\
         ## Class basis\n\
         Retiring a bead as superseded is terminal, and only the groomer or the operator may confirm it.\n\n\
         ## What was read\n\
         law-escalate-decisions-not-problems and the supersede duty: the duty confirms a successor that has landed without asking, and this one is not recorded as landed, so neither decides it.\n"
    )
}

/// `<short sha> <subject>` of the newest commit on the successor's landing ref naming it.
fn landing_commit(id: &str) -> Option<String> {
    let repo = submit_repo(id).ok()?;
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let reg = spira_config::repos::Registry::from_env(env, std::path::Path::new(&home));
    let root = reg.root(&repo)?;
    let landref = spira_config::repos::landref(&reg, &root)?;
    let out = state_store::phases::child("git", || {
        crate::git_evidence::git_in(std::path::Path::new(&root))?
            .args([
                "log",
                "-n",
                "50",
                "--fixed-strings",
                &format!("--grep={id}"),
                "--format=%h%x1f%s%x1f%B%x1e",
                &landref,
            ])
            .output()
    })
    .ok()
    .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout)
        .split('\x1e')
        .map(|r| r.trim_start_matches('\n'))
        .find_map(|rec| {
            let mut f = rec.splitn(3, '\x1f');
            let (sha, subject, message) = (f.next()?, f.next()?, f.next()?);
            crate::git_evidence::message_names_bead(message, id)
                .then(|| format!("{sha} ({subject})"))
        })
}

// ---- the lane verbs and the persona gate (sp-st0mm) --------------------------------------
//
// Operator order 2026-10-05: no dwarf model runs `bd`. Everything a persona legitimately does
// to the graph — including to beads OTHER than the one it was called for (a groomer closes
// duplicates, ops adds a dependency, czar ejects a member) — is a named verb here, and this
// broker is the only thing that calls bd or a bd-calling tool on its behalf. Each verb is one
// narrow operation with its arguments validated; there is deliberately no "run this bd
// command" passthrough, because that would re-open exactly the hole this closes.
//
// Who may run what is ONE table, [`ALLOW`]. The caller's persona is the `--actor` the `work`
// client appends from its own environment (`SPIRA_RUNE`, else `SPIRA_WORK_ACTOR`); the
// client refuses a user-typed `--actor`.

/// Every verb that is not bound to the called bead. The bound verbs above act on the
/// bead the client is bound to; these name their target (or none) themselves.
pub const LANE_VERBS: &[&str] = &[
    "ask",
    "read",
    "list",
    "search",
    "open-items",
    "note-on",
    "label-add",
    "label-remove",
    "dep-add",
    "relate",
    "reopen",
    "close-other",
    "file",
    "groom",
    "incident",
    "sop",
    "census",
    "queue",
    "landing-pass",
    "strand",
    "fence",
    "hel",
    "mender",
    "pass-done",
    "skuld-file",
    "skuld-amend",
    "skuld-redraft",
    "skuld-decline",
    "skuld-held",
];

const BOUND_VERBS: &[&str] = &[
    "show",
    "note",
    "submit",
    "done",
    "blocked",
    "file-followup",
    "split",
    "superseded-by",
    "stack-on",
    "ack",
    "logs",
    "cite-check",
    "verdict",
    "source-verdict",
    "issue-match",
];

/// The tool verbs: `work <verb> <sub> ...` runs `<program> <sub> ...` — a harness tool that
/// itself reaches bd, with `<sub>` one of the operations [`ALLOW`] names for it. `census`
/// takes no subcommand.
const TOOLS: &[(&str, &str)] = &[
    ("groom", "groomer"),
    ("incident", "incident.sh"),
    ("sop", "sop"),
    ("census", "census"),
    ("queue", "queue"),
    ("landing-pass", "landing-pass"),
    ("strand", "strand"),
    ("hel", "hel"),
    ("mender", "mender"),
];

/// A tool call's wall: a groomer sweep or a queue step reads the whole graph, so this is the
/// tool's own runtime bound, not a query deadline.
// batch-job: a broker-run harness tool (groomer sweep, queue step), bounded at 300 s.
const TOOL_SECS: u64 = 300;

pub fn is_tool(verb: &str) -> bool {
    TOOLS.iter().any(|(v, _)| *v == verb)
}

/// The verbs that run a brokered tool (lint, testenv, bead.sh, a harness sweep) and so wait on
/// the client's tool bound, not the store-call deadline; `work`'s client waits the same set.
pub fn brokers_tool(verb: &str) -> bool {
    is_tool(verb)
        || LANE_VERBS.contains(&verb)
        || matches!(
            verb,
            "file-followup"
                | "split"
                | "submit"
                | "sheet"
                | "ack"
                | "verdict"
                | "source-verdict"
                | "issue-match"
        )
}

/// The brokered verbs that start no program in the scheduler: a content read, a config lookup, or a note or label write the service makes itself.
const ANSWERED_IN_SERVICE: &[&str] = &[
    "read",
    "list",
    "search",
    "open-items",
    "fence",
    "note-on",
    "label-add",
    "label-remove",
];

/// The answered-in-service verbs held to the latency limit like any store call, not exempted as
/// batch jobs: the writes, and `open-items`, which every filing asks.
pub fn held_to_latency_limit(verb: &str) -> bool {
    matches!(
        verb,
        "note-on" | "label-add" | "label-remove" | "open-items"
    )
}

/// The verbs lc-serve records as a request for the scheduler to run: the brokered tools not answered in the service.
pub fn exec_verb(verb: &str) -> bool {
    (brokers_tool(verb) && !ANSWERED_IN_SERVICE.contains(&verb))
        || matches!(verb, "blocked" | "superseded-by" | "stack-on")
}

fn is_ledger_read(verb: &str, args: &[String]) -> bool {
    verb == "source-verdict" && ::bead::source_check::ledger_read(args).is_some()
}

/// Whether a serving lc-serve leaves this call to the scheduler: a recorded verb, other than the
/// source check's `show`s, which only read and are too large for a recorded answer.
fn recorded_for_scheduler(verb: &str, rest: &[String]) -> bool {
    exec_verb(verb)
        && !(verb == "source-verdict"
            && split_reserved(rest)
                .args
                .first()
                .is_some_and(|a| a == "show"))
}

/// How long the scheduler lets a recorded verb run: the tool bound every program-running verb keeps.
pub fn exec_bound_ms(verb: &str) -> u64 {
    match verb {
        "submit" => TOOL_SECS.max(PROOF_BUDGET_SECS + 30) * 1000,
        _ => TOOL_SECS * 1000,
    }
}

/// The answer to a verb recorded for the scheduler: its id, on a line the client recognises.
pub fn queued_answer(id: &str) -> String {
    format!("queued {id}")
}

/// The refusal for `verb` when the scheduler would not run a request for it.
pub(crate) fn unrunnable(verb: &str) -> Option<String> {
    let hold = match spira_config::process::cfg("SPIRA_RUNTIME_SOCKET") {
        Ok(socket) => crate::work_hold::ask(std::path::Path::new(&socket))?,
        Err(why) => crate::work_hold::Hold::NotAnswering {
            socket: "SPIRA_RUNTIME_SOCKET".into(),
            why,
        },
    };
    Some(crate::work_hold::refusal(verb, &hold))
}

/// Records `args` (`<bead> <verb> ...`) as a request for the scheduler and answers with its id.
fn record(bead_id: &str, args: &[String]) -> (i32, String) {
    if let Some(refused) = unrunnable(&args[1]) {
        return (REFUSED, refused);
    }
    let call = split_reserved(&args[2..]);
    let mut argv = vec!["work".to_string(), bead_id.to_string(), args[1].clone()];
    argv.extend(call.args.iter().cloned());
    record_argv(
        bead_id,
        call.actor.as_deref().unwrap_or(""),
        &argv,
        call.stdin.as_deref(),
        exec_bound_ms(&args[1]),
    )
}

/// Records an `argv` for the scheduler's `work-exec` and answers with the id the store allocated.
pub fn record_argv(
    bead: &str,
    actor: &str,
    argv: &[String],
    stdin: Option<&str>,
    bound_ms: u64,
) -> (i32, String) {
    let store = match crate::control::served::store() {
        Ok(s) => s,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: {e}")),
    };
    match store.put_work_request(
        &crate::control::work_requests::NewRequest {
            bead,
            actor,
            argv,
            stdin,
            bound_ms,
            wait_ms: spira_store::lc_call::start_wait().as_millis() as u64,
            ask: None,
        },
        crate::db::now_epoch(),
        &crate::control::served::call_request_id(),
    ) {
        Ok(id) => (0, queued_answer(&id)),
        Err(e) => (
            CANNOT_TELL,
            format!("cannot tell: recording the request: {e}"),
        ),
    }
}

/// A world's stand-in for the scheduler's `broker.exec`: takes each queued request and runs it
/// in a thread of this process, until the service stops answering.
pub fn run_queue() -> (i32, String) {
    let call =
        |args: &[&str]| crate::plane::call(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    let mut last_failure: Option<String> = None;
    loop {
        let polled = poll_once(&call, |id| {
            std::thread::spawn(move || exec(&id));
        });
        if let Some(line) = poll_report(&mut last_failure, &polled) {
            eprintln!("work-run: {line}");
        }
        std::thread::sleep(std::time::Duration::from_millis(100)); // waits-on: nothing; polls the queue while the service answers
    }
}

/// The line a poll's outcome earns in the log: a failure that differs from the last one, or the
/// first success after a failure. `last_failure` is the text last reported.
fn poll_report(
    last_failure: &mut Option<String>,
    polled: &Result<usize, String>,
) -> Option<String> {
    match polled {
        Ok(_) => last_failure
            .take()
            .map(|_| "the queue answers again".to_string()),
        Err(failure) if last_failure.as_ref() != Some(failure) => {
            *last_failure = Some(failure.clone());
            Some(failure.clone())
        }
        Err(_) => None,
    }
}

/// One poll of the queue: takes each queued request and hands its id to `start`. A failed list is
/// an error, never an empty queue; a failed `take` means another runner has it, so it is skipped.
fn poll_once(
    call: &dyn Fn(&[&str]) -> (i32, String),
    start: impl Fn(String),
) -> Result<usize, String> {
    let (code, listed) = call(&["work-request", "list", "--state", "queued"]);
    if code != 0 {
        return Err(format!(
            "listing queued requests failed, code {code}: {listed}"
        ));
    }
    let queued: Vec<crate::control::work_requests::WorkRequest> = serde_json::from_str(&listed).map_err(|e| format!("listing queued requests gave an answer that is not the request list ({e}): {listed}"))?;
    let mut taken = 0;
    for r in queued {
        if call(&["work-request", "take", &r.id, "--actor", "spira-runtime"]).0 == 0 {
            taken += 1;
            start(r.id);
        }
    }
    Ok(taken)
}

/// Runs the recorded request `id` in this process and records its exit code and output. This is
/// `spira-lc work-exec`, started by the scheduler; every store call it makes goes to lc-serve.
pub fn exec(id: &str) -> (i32, String) {
    let call =
        |args: &[&str]| crate::plane::call(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    let (code, shown) = call(&["work-request", "show", id]);
    if code != 0 {
        return (code, shown);
    }
    let request: crate::control::work_requests::WorkRequest = match serde_json::from_str(&shown) {
        Ok(r) => r,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: work-exec {id}: {e}")),
    };
    if request.ask.is_some() {
        let (held, said) = call(&["work-request", "fence", id]);
        if held != 0 {
            return (held, said);
        }
    }
    let (code, out) = run_recorded(&request);
    let answer = request.ask.as_ref().map(|_| match code {
        0 => "applied",
        REFUSED => "refused",
        _ => "undecided",
    });
    let mut finish = vec![
        "work-request".to_string(),
        "finish".into(),
        id.into(),
        "--code".into(),
        code.to_string(),
    ];
    if let Some(answer) = answer {
        finish.extend(["--answer".to_string(), answer.into()]);
    }
    finish.extend(["--stdin".to_string(), out]);
    let (done, said) = crate::plane::call(&finish);
    if done == 0 {
        (0, String::new())
    } else {
        (done, said)
    }
}

fn run_recorded(request: &crate::control::work_requests::WorkRequest) -> (i32, String) {
    let mut argv = request.argv.clone();
    if let Some(body) = &request.stdin {
        argv.extend(["--stdin".to_string(), body.clone()]);
    }
    if !request.actor.is_empty() {
        argv.extend(["--actor".to_string(), request.actor.clone()]);
    }
    let (Some(bead), Some(verb)) = (argv.get(1).cloned(), argv.get(2).cloned()) else {
        return (
            CANNOT_TELL,
            format!(
                "work-exec {}: the recorded request names no verb",
                request.id
            ),
        );
    };
    run(&bead, &verb, &argv[3..], &mut crate::source_check::Live)
}

const ANY: &[&str] = &["*"];
const LEDGER_READ_OP: &str = "source-verdict ledger";
const MATCH_FILE_OP: &str = "issue-match file";

/// THE allow table: operation → the personas that may run it (`*`: every persona). An
/// operation absent from this table is refused for everyone. A tool verb's operation is
/// `"<verb> <sub>"`.
pub const ALLOW: &[(&str, &[&str])] = &[
    // Bound to the called bead: every persona acts on its own bead.
    ("show", ANY),
    ("note", ANY),
    ("submit", ANY),
    ("done", ANY),
    ("blocked", ANY),
    ("sheet", &["skuld"]),
    ("file-followup", ANY),
    ("split", ANY),
    ("superseded-by", ANY),
    ("stack-on", &["builder"]),
    ("ack", ANY),
    ("logs", ANY),
    ("cite-check", ANY),
    ("verdict", &["steward"]),
    ("source-verdict", &[::bead::source_check::RUNE]),
    ("issue-match", &[crate::issue_match::PERSONA]),
    (MATCH_FILE_OP, &["reconciler", "concierge"]),
    // `source-verdict show <request>`: the recorded verdicts, read back.
    (LEDGER_READ_OP, ANY),
    // Reads and the operator mailbox.
    ("ask", ANY),
    ("read", ANY),
    ("list", ANY),
    ("search", ANY),
    ("open-items", ANY),
    // Writes to other beads.
    (
        "note-on",
        &[
            "groomer",
            "czar",
            "mimir",
            "batcher",
            "warden",
            "reconciler",
            "strand",
        ],
    ),
    ("label-add", &["groomer", "batcher", "mimir"]),
    ("label-remove", &["groomer", "batcher"]),
    ("dep-add", &["groomer", "batcher", "czar", "warden"]),
    ("relate", &["groomer"]),
    ("reopen", &["groomer", "czar", "mimir"]),
    ("close-other", &["czar"]),
    (
        "file",
        &[
            "spike",
            "mimir",
            "czar",
            "groomer",
            "batcher",
            "warden",
            "reconciler",
            "strand",
            ::bead::steward::DISPATCHER,
            ::bead::steward::OVERRULER,
            ::bead::steward::RULER,
            ::bead::source_check::DISPATCHER,
        ],
    ),
    ("skuld-file", &[drafts::FILER]),
    ("skuld-amend", &[drafts::FILER]),
    ("skuld-redraft", &[drafts::FILER]),
    ("skuld-decline", &[drafts::FILER]),
    ("skuld-held", &[drafts::FILER]),
    // Tools.
    ("groom sweep", &["groomer"]),
    ("groom split-piece", &["groomer"]),
    ("groom supersede", &["groomer"]),
    ("groom close", &["groomer"]),
    ("groom correct-lane", &["groomer"]),
    ("groom depends-on-fix", &["groomer"]),
    ("groom unpoison", &["groomer"]),
    ("groom triage-poison", &["groomer"]),
    ("groom deadlocked", &["groomer"]),
    ("groom unwanted", &["groomer"]),
    ("incident list", &["czar"]),
    ("incident file", &["czar"]),
    ("incident collapse", &["czar"]),
    ("sop match", &[]),
    ("sop show", &[]),
    ("sop list", &[]),
    ("sop log", &[]),
    ("sop applied", &[]),
    ("sop write", &[]),
    ("census", &["mimir"]),
    ("pass-done", &["groomer", "mimir"]),
    ("queue stats", &["czar"]),
    ("queue step", &["czar"]),
    ("queue eject", &["czar"]),
    ("queue abandon", &["czar"]),
    ("landing-pass halt", &["czar"]),
    ("strand report", &["czar", "groomer"]),
    ("strand detect-livelocked", &["groomer"]),
    ("fence", &["czar"]),
    ("hel --dry-run", &["czar"]),
    ("mender start", &["mender"]),
    ("mender pack", &["mender"]),
    ("mender diff", &["mender"]),
    ("mender bead", &["mender"]),
    ("mender paths", &["mender"]),
    ("mender attribution", &["mender"]),
    ("mender rerun", &["mender"]),
    ("mender members", &["mender"]),
    ("mender failures", &["mender"]),
    ("mender passes", &["mender"]),
    ("mender verdicts", &["mender"]),
    ("mender landing", &["mender"]),
    ("mender triaged", &["mender"]),
    ("mender move", &["mender"]),
    ("mender diagnose", &["mender"]),
    ("mender outcome", &["mender"]),
    ("mender death", &["mender"]),
    ("mender hold", &["warden"]),
];

/// A request's own arguments with the client's reserved trailer split off: `... [--stdin
/// <text>] --actor <persona>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub actor: Option<String>,
    actors: usize,
}

pub fn split_reserved(rest: &[String]) -> Call {
    let mut args = rest.to_vec();
    let (mut actor, mut stdin) = (None, None);
    if args.len() >= 2 && args[args.len() - 2] == "--actor" {
        actor = args.pop();
        args.pop();
    }
    if args.len() >= 2 && args[args.len() - 2] == "--stdin" {
        stdin = args.pop();
        args.pop();
    }
    let actors = rest.iter().filter(|a| *a == "--actor").count();
    Call {
        args,
        stdin,
        actor,
        actors,
    }
}

/// The operation key [`ALLOW`] is read with.
pub fn op_key(verb: &str, args: &[String]) -> String {
    if is_ledger_read(verb, args) {
        return LEDGER_READ_OP.to_string();
    }
    if verb == "issue-match" && args.first().is_some_and(|a| a == "file") {
        return MATCH_FILE_OP.to_string();
    }
    match TOOLS.iter().find(|(v, _)| *v == verb) {
        Some(_) if verb != "census" => {
            format!("{verb} {}", args.first().map(String::as_str).unwrap_or(""))
        }
        _ => verb.to_string(),
    }
}

/// May `actor` run `op`? `Err` is the refusal to answer with.
pub fn permitted(op: &str, actor: Option<&str>) -> Result<(), (i32, String)> {
    let Some((_, who)) = ALLOW.iter().find(|(k, _)| *k == op) else {
        return Err((
            REFUSED,
            format!("refused: `work {op}` is not an operation any persona may run"),
        ));
    };
    if who.contains(&"*") {
        return Ok(());
    }
    let Some(actor) = actor else {
        return Err((
            REFUSED,
            format!("refused: `work {op}` needs the caller's persona (--actor) and none was sent"),
        ));
    };
    if who.contains(&actor) {
        Ok(())
    } else {
        Err((
            REFUSED,
            format!(
                "refused: persona {actor} may not run `work {op}` (allowed: {})",
                who.join(", ")
            ),
        ))
    }
}

fn gate(verb: &str, rest: &[String]) -> Result<(), (i32, String)> {
    if !BOUND_VERBS.contains(&verb) && !LANE_VERBS.contains(&verb) {
        return Ok(()); // dispatch's own "unknown verb" answer
    }
    let call = split_reserved(rest);
    if call.actors > 1 {
        return Err((REFUSED, format!("refused: work {verb}: more than one --actor — the persona is the client's to send, never the caller's")));
    }
    if call.actor.as_deref() == Some(::bead::steward::RUNE)
        && matches!(verb, "file" | "file-followup" | "split")
    {
        crate::bd::record_event("spira_steward_filing_refusals", "work");
        return Err((REFUSED, format!("refused: work {verb}: a steward session cannot file work; record a verdict with `work verdict`, or note it with `work note`")));
    }
    if call.actor.as_deref() == Some("mender") && matches!(verb, "ask" | "blocked") {
        return Err((REFUSED, format!("refused: work {verb}: a mender asks nobody (law-a-mender-never-asks-the-operator); record the outcome with `work mender outcome <spec> <kind>`, and put a question you cannot settle in its diagnosis with `unsure`. The machine reports a mend that changed a gate, a fence or a test's expectation")));
    }
    let op = op_key(verb, &call.args);
    permitted(&op, call.actor.as_deref())
}

/// One thing a lane verb does: a bd call, a harness tool, — after a `bead.sh file` for a
/// persona — the lifecycle row for the id it printed, or — after a bound session's
/// question reached the operator — the `ask` hold on the asking session's own bead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Bd {
        args: Vec<String>,
        stdin: Option<String>,
    },
    /// `work list`: the lifecycle rows in these states (every non-terminal state when empty,
    /// every state with `all`), joined to the SQL reader's content rows narrowed by `filters`.
    LcList {
        states: Vec<String>,
        all: bool,
        filters: Vec<String>,
        json: bool,
        full: bool,
        limit: Option<usize>,
    },
    /// `work read`: another bead, answered by the SQL reader.
    Read {
        id: String,
        json: bool,
    },
    /// `work search`: the SQL reader's `search`, ranked as the door ranks it.
    Search {
        query: String,
        limit: Option<String>,
        json: bool,
    },
    /// `work open-items`: one repository's READY and REWORK items, or with `in_flight` also WORKING, SUBMITTED and CERTIFIED, each with its `## Outcome` text, and the in-flight ones with the paths their branch has changed against the landing ref.
    OpenItems {
        repo: String,
        exclude: Vec<String>,
        in_flight: bool,
        json: bool,
    },
    Tool {
        program: &'static str,
        args: Vec<String>,
        stdin: Option<String>,
    },
    CreateRow {
        repo: String,
    },
    /// `work pass-done`: the session's persona finished its pass, said retained on
    /// `persona/<rune>/pass`.
    PassDone {
        rune: &'static str,
        session: String,
    },
    /// `Hold { Ask, OperatorQuestion }` on `bead`: the bead waits on the question's answer
    /// (only a `Reply` or `AskWithdrawn` lifts it), and dwarf's teardown reads the hold to
    /// release the session operator-wait, uncharged (sp-v62vn follow-up: it replaced the
    /// `<bead>.operator-wait` marker `mail` wrote, which a restricted model cannot run).
    AskHold {
        bead: String,
        question: String,
    },
    /// `mail send operator|concierge ...` for `work ask`, run with `BEAD_ID=<classify_as>`: mail's
    /// escalation-class check (`mail::cmds::class_refusal`) engages only when BEAD_ID is set, and
    /// the broker's own process has none.
    Ask {
        args: Vec<String>,
        stdin: String,
        classify_as: String,
    },
}

fn s(x: &str) -> String {
    x.to_string()
}

fn usage(verb: &str, msg: &str) -> (i32, String) {
    (CANNOT_TELL, format!("work {verb}: {msg}"))
}

pub(crate) fn is_bead_id(prefix: &str, x: &str) -> bool {
    let tail = x
        .split_at_checked(prefix.len())
        .filter(|(head, _)| head.eq_ignore_ascii_case(prefix))
        .and_then(|(_, rest)| rest.strip_prefix('-'));
    !prefix.is_empty()
        && tail.is_some_and(|t| {
            !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
        })
}

fn bead_arg(
    prefix: &str,
    verb: &str,
    args: &[String],
    i: usize,
    what: &str,
) -> Result<String, (i32, String)> {
    match args.get(i) {
        Some(id) if is_bead_id(prefix, id) => Ok(id.clone()),
        Some(other) => Err(usage(
            verb,
            &format!("{what} must be a bead id, not {other:?}"),
        )),
        None => Err(usage(verb, &format!("missing {what}"))),
    }
}

/// `--flag value` pairs and bare switches from `args[from..]`, every token checked against
/// `values`/`switches`; anything else is refused rather than forwarded.
#[allow(clippy::type_complexity)]
fn parse_flags(
    verb: &str,
    args: &[String],
    from: usize,
    values: &[&str],
    switches: &[&str],
) -> Result<Vec<(String, Option<String>)>, (i32, String)> {
    let mut out = Vec::new();
    let mut i = from;
    while i < args.len() {
        let a = args[i].as_str();
        if values.contains(&a) {
            let Some(v) = args.get(i + 1) else {
                return Err(usage(verb, &format!("{a} needs a value")));
            };
            out.push((a.to_string(), Some(v.clone())));
            i += 2;
        } else if switches.contains(&a) {
            out.push((a.to_string(), None));
            i += 1;
        } else {
            return Err(usage(verb, &format!("unexpected argument {a:?}")));
        }
    }
    Ok(out)
}

fn get<'a>(flags: &'a [(String, Option<String>)], name: &str) -> Option<&'a str> {
    flags
        .iter()
        .find(|(k, _)| k == name)
        .and_then(|(_, v)| v.as_deref())
}

fn flatten(flags: &[(String, Option<String>)]) -> Vec<String> {
    flags
        .iter()
        .flat_map(|(k, v)| std::iter::once(k.clone()).chain(v.clone()))
        .collect()
}

/// The mail display name a persona sends as (`From: <name> <persona@spira>`).
pub fn display_name(actor: &str) -> String {
    match actor {
        "batcher" => "Judge".to_string(),
        _ => {
            let mut c = actor.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        }
    }
}

/// The label a lane verb never adds or removes: poison is lifted only by `groom unpoison`
/// with its cause and evidence (sp-pl7zg's `spira-claim unpoison` discipline), never by a
/// bare label edit.
const POISON_LABEL: &str = "spira-poison";

/// What a lane verb does, decided from its arguments alone — no I/O, so every rule below is
/// covered without a fixture. `bound` is the client's called bead (`-` when unbound).
pub fn plan(
    prefix: &str,
    verb: &str,
    bound: &str,
    call: &Call,
) -> Result<Vec<Step>, (i32, String)> {
    let a = &call.args;
    let actor = call.actor.as_deref().unwrap_or("dwarf");
    let bd = |args: Vec<String>| Step::Bd { args, stdin: None };
    match verb {
        "read" => {
            let id = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            let f = parse_flags(verb, a, 1, &[], &["--json"])?;
            Ok(vec![Step::Read {
                id,
                json: f.iter().any(|(k, _)| k == "--json"),
            }])
        }
        "list" => {
            if a.iter().any(|x| x == "--status") {
                return Err(usage(verb, "--status is bd's status; a bead's state is the lifecycle's — use --state <STATE[,STATE]>"));
            }
            let f = parse_flags(
                verb,
                a,
                0,
                &["--state", "--label", "--title-contains", "--limit"],
                &["--json", "--all", "--full"],
            )?;
            let mut states = Vec::new();
            for st in get(&f, "--state").into_iter().flat_map(|v| v.split(',')) {
                let up = st.to_ascii_uppercase();
                if bead::BeadState::from_str(&up).is_none() {
                    return Err(usage(
                        verb,
                        &format!("--state {st:?} is not a lifecycle state"),
                    ));
                }
                states.push(up);
            }
            let limit = match get(&f, "--limit") {
                Some(n) => Some(
                    n.parse::<usize>()
                        .map_err(|_| usage(verb, &format!("--limit {n:?} is not a number")))?,
                ),
                None => None,
            };
            let mut filters = Vec::new();
            for k in ["--label", "--title-contains"] {
                if let Some(v) = get(&f, k) {
                    filters.extend([s(k), v.to_string()]);
                }
            }
            Ok(vec![Step::LcList {
                states,
                all: f.iter().any(|(k, _)| k == "--all"),
                filters,
                json: f.iter().any(|(k, _)| k == "--json"),
                full: f.iter().any(|(k, _)| k == "--full"),
                limit,
            }])
        }
        "pass-done" => {
            let f = parse_flags(verb, a, 0, &["--session"], &[])?;
            let session = get(&f, "--session")
                .filter(|v| !v.is_empty())
                .ok_or_else(|| usage(verb, "no session: SPIRA_DWARF names the one finishing"))?;
            let rune = spira_pub::persona::rune_of(actor)
                .ok_or_else(|| usage(verb, &format!("{actor} has no pass to finish")))?;
            Ok(vec![Step::PassDone {
                rune,
                session: session.to_string(),
            }])
        }
        "search" => {
            let Some(q) = a.first().filter(|q| !q.is_empty() && !q.starts_with('-')) else {
                return Err(usage(verb, "missing <query>"));
            };
            let f = parse_flags(verb, a, 1, &["--limit"], &["--json"])?;
            Ok(vec![Step::Search {
                query: q.clone(),
                limit: get(&f, "--limit").map(str::to_string),
                json: f.iter().any(|(k, _)| k == "--json"),
            }])
        }
        "open-items" => {
            const WANT: &str =
                "work open-items --repo <name> [--exclude <id,…>] [--in-flight] [--json]";
            let refuse = |why: String| usage(verb, &format!("{why}; usage: {WANT}"));
            let f = parse_flags(
                verb,
                a,
                0,
                &["--repo", "--exclude"],
                &["--in-flight", "--json"],
            )
            .map_err(|(_, why)| refuse(why))?;
            let Some(repo) = get(&f, "--repo").filter(|r| !r.is_empty() && !r.starts_with('-'))
            else {
                return Err(refuse("--repo <name> is required".into()));
            };
            let exclude: Vec<String> = get(&f, "--exclude")
                .into_iter()
                .flat_map(|v| v.split(','))
                .filter(|x| !x.is_empty())
                .map(str::to_string)
                .collect();
            if let Some(bad) = exclude.iter().find(|x| !is_bead_id(prefix, x)) {
                return Err(refuse(format!("--exclude {bad:?} is not a bead id")));
            }
            Ok(vec![Step::OpenItems {
                repo: repo.to_string(),
                exclude,
                in_flight: f.iter().any(|(k, _)| k == "--in-flight"),
                json: f.iter().any(|(k, _)| k == "--json"),
            }])
        }
        "note-on" => {
            let id = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            match (a.get(1).map(String::as_str), a.len()) {
                (Some("-"), 2) => match &call.stdin {
                    Some(text) => Ok(vec![Step::Bd {
                        args: vec![
                            s("note"),
                            id,
                            s("--stdin"),
                            s("--writer"),
                            format!("note-on:{actor}"),
                        ],
                        stdin: Some(text.clone()),
                    }]),
                    None => Err(usage(verb, "`-` given but no text arrived on stdin")),
                },
                (Some(text), 2) if !text.is_empty() => Ok(vec![bd(vec![
                    s("note"),
                    id,
                    text.to_string(),
                    s("--writer"),
                    format!("note-on:{actor}"),
                ])]),
                _ => Err(usage(verb, "want <bead-id> \"<text>\" (or - for stdin)")),
            }
        }
        "label-add" | "label-remove" => {
            let id = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            let Some(label) = a.get(1).filter(|_| a.len() == 2) else {
                return Err(usage(verb, "want <bead-id> <label>"));
            };
            if label.is_empty()
                || label.starts_with('-')
                || label.contains(',')
                || label.chars().any(char::is_whitespace)
            {
                return Err(usage(verb, &format!("{label:?} is not one label")));
            }
            if label == POISON_LABEL {
                return Err((REFUSED, format!("refused: work {verb}: poison is lifted with `work groom unpoison <id> --cause .. --evidence ..`, never by a label edit")));
            }
            let op = if verb == "label-add" { "add" } else { "remove" };
            Ok(vec![bd(vec![s("label"), s(op), id, label.clone()])])
        }
        "dep-add" => {
            let id = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            let on = bead_arg(prefix, verb, a, 1, "<depends-on-id>")?;
            let f = parse_flags(verb, a, 2, &["--type"], &[])?;
            if let Some(t) = get(&f, "--type") {
                if !["blocks", "related", "parent-child", "discovered-from"].contains(&t) {
                    return Err(usage(
                        verb,
                        &format!(
                            "--type {t:?} (want blocks, related, parent-child, discovered-from)"
                        ),
                    ));
                }
            }
            // bead.sh's own wrapper, not raw `bd dep add`: it refuses a blocks edge onto an
            // incident bead, which has no completion path (law-a-refusal-names-its-exit).
            Ok(vec![Step::Tool {
                program: "bead.sh",
                args: [vec![s("dep"), s("add"), id, on], flatten(&f)].concat(),
                stdin: None,
            }])
        }
        "relate" => {
            let x = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            let y = bead_arg(prefix, verb, a, 1, "<other-bead-id>")?;
            if a.len() != 2 {
                return Err(usage(verb, "want <bead-id> <other-bead-id>"));
            }
            Ok(vec![bd(vec![s("dep"), s("relate"), x, y])])
        }
        "reopen" => {
            let id = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            let f = parse_flags(verb, a, 1, &["--evidence"], &[])?;
            let Some(ev) = get(&f, "--evidence").filter(|e| !e.trim().is_empty()) else {
                return Err(usage(verb, "--evidence <text> is required: a reopen with no evidence hands the next session nothing"));
            };
            Ok(vec![
                Step::Tool {
                    program: "spira-lc",
                    args: vec![
                        s("reopen"),
                        id.clone(),
                        s("operator-reopen"),
                        actor.to_string(),
                    ],
                    stdin: None,
                },
                Step::Bd {
                    args: vec![
                        s("note"),
                        id,
                        s("--stdin"),
                        s("--writer"),
                        format!("reopen:{actor}"),
                    ],
                    stdin: Some(format!("reopened by {actor}: {ev}")),
                },
            ])
        }
        "close-other" => {
            let id = bead_arg(prefix, verb, a, 0, "<bead-id>")?;
            let f = parse_flags(verb, a, 1, &["--evidence"], &[])?;
            let Some(ev) = get(&f, "--evidence").filter(|e| !e.trim().is_empty()) else {
                return Err(usage(verb, "--evidence <text> is required"));
            };
            Ok(vec![Step::Tool {
                program: "groomer",
                args: vec![s("close"), id, s("--evidence"), ev.to_string()],
                stdin: None,
            }])
        }
        "file" => {
            let Some(title) = a
                .first()
                .filter(|t| !t.trim().is_empty() && !t.starts_with('-'))
            else {
                return Err(usage(verb, "missing \"<title>\""));
            };
            let f = parse_flags(
                verb,
                a,
                1,
                &[
                    "--for",
                    "--kind",
                    "--repo",
                    "--priority",
                    "--parent",
                    "--body-file",
                    "--issue",
                ],
                &["--no-issue", "--contract-fix", ANSWER_REFUSAL],
            )?;
            let persona = get(&f, "--for");
            if persona.is_some() == get(&f, "--kind").is_some() {
                return Err(usage(
                    verb,
                    "exactly one of --for <persona> (work) or --kind <kind> (a record) is required",
                ));
            }
            if persona.is_some() && get(&f, "--repo").is_none() {
                return Err(usage(verb, "--for needs --repo <name>"));
            }
            if let Some(p) = get(&f, "--parent") {
                if !is_bead_id(prefix, p) {
                    return Err(usage(verb, &format!("--parent {p:?} is not a bead id")));
                }
            }
            match get(&f, "--body-file") {
                Some("-") if call.stdin.is_none() => {
                    return Err(usage(
                        verb,
                        "--body-file - given but no body arrived on stdin",
                    ))
                }
                Some("-") | None => {}
                Some(other) => {
                    return Err(usage(
                        verb,
                        &format!(
                        "--body-file {other:?}: the client sends the body; the broker reads only -"
                    ),
                    ))
                }
            }
            let mut steps = vec![Step::Tool {
                program: "bead.sh",
                args: [vec![s("file"), title.clone()], flatten(&f)]
                    .concat()
                    .into_iter()
                    .filter(|a| a != ANSWER_REFUSAL)
                    .collect(),
                stdin: call.stdin.clone(),
            }];
            if persona.is_some() {
                steps.push(Step::CreateRow {
                    repo: get(&f, "--repo").unwrap_or_default().to_string(),
                });
            }
            Ok(steps)
        }
        "ask" => {
            let f = parse_flags(
                verb,
                a,
                0,
                &[
                    "--subject",
                    "--kind",
                    "--default",
                    "--class",
                    "--to",
                    "--bead",
                    "--body-file",
                ],
                &["--dry-run"],
            )?;
            let dry_run = f.iter().any(|(k, _)| k == "--dry-run");
            let (Some(subject), Some(kind), Some(default)) = (
                get(&f, "--subject"),
                get(&f, "--kind"),
                get(&f, "--default"),
            ) else {
                return Err(usage(verb, "--subject, --kind and --default are all required (an ask without a default is incomplete)"));
            };
            if let Some(e) = not_a_question(subject) {
                return Err(usage(verb, &format!("{e}; usage: work ask --subject \"<the question>\" --kind question --default \"<what you would do>\"")));
            }
            if !MAIL_KINDS.contains(&kind) {
                return Err(usage(
                    verb,
                    &format!("--kind {kind:?} (want one of {})", MAIL_KINDS.join(", ")),
                ));
            }
            let cited = match get(&f, "--bead") {
                Some(b) if is_bead_id(prefix, b) => Some(b.to_string()),
                Some(b) => return Err(usage(verb, &format!("--bead {b:?} is not a bead id"))),
                None if is_bead_id(prefix, bound) => Some(bound.to_string()),
                None => None,
            };
            let body = match (get(&f, "--body-file"), &call.stdin) {
                (Some("-"), Some(text)) => text.clone(),
                (Some(other), _) => {
                    return Err(usage(
                        verb,
                        &format!("--body-file {other:?}: the client sends the body on stdin"),
                    ))
                }
                (None, _) => question_body(subject, default),
            };
            let unnamed = (actor == ::bead::source_check::RUNE).then_some("concierge");
            let to = AskTo::parse(get(&f, "--to").or(unnamed))
                .map_err(|e| usage(verb, &format!("{e}; usage: work ask --subject \"<the question>\" --kind question --default \"<what you would do>\" [--to operator|concierge]")))?
                .refused_to(verb, actor)?;
            if to == AskTo::Concierge && get(&f, "--class").is_some() {
                return Err(usage(
                    verb,
                    "--class is the operator's; a Concierge question has no class",
                ));
            }
            let mut args = vec![
                s("send"),
                s(to.mailbox()),
                s("--from"),
                format!("{} <{actor}@spira>", display_name(actor)),
                s("--subject"),
                subject.to_string(),
                s("--kind"),
                kind.to_string(),
                s("--default"),
                default.to_string(),
            ];
            if let Some(c) = get(&f, "--class") {
                args.extend([s("--class"), c.to_string()]);
            }
            let own = cited.as_deref() == Some(bound) && is_bead_id(prefix, bound);
            // mail reads BEAD_ID only as "a dwarf is asking"; a caller bound to nothing and
            // citing nothing is still a persona asking, so it is classified too.
            let classify_as = cited.clone().unwrap_or_else(|| bound.to_string());
            if let Some(b) = cited {
                args.extend([s("--bead"), b]);
            }
            if dry_run {
                args.push(s("--dry-run"));
                return Ok(vec![Step::Ask {
                    args,
                    stdin: body,
                    classify_as,
                }]);
            }
            let mut steps = vec![Step::Ask {
                args,
                stdin: body,
                classify_as,
            }];
            // A bound session's question about its OWN bead is a wait on the answer: that
            // bead is held once the question is delivered (the mail goes first, so a hold
            // never stands without a question behind it). A question citing another bead —
            // the groomer's "Close <id>?" — is not this session's wait, and holds nothing.
            if kind == "question" && own {
                steps.push(Step::AskHold {
                    bead: bound.to_string(),
                    question: subject.to_string(),
                });
            }
            Ok(steps)
        }
        tool => {
            let Some(&(_, program)) = TOOLS.iter().find(|(v, _)| *v == tool) else {
                return Err(usage(tool, "unknown verb"));
            };
            if tool == "census" && !(a.is_empty() || a == &[s("--with-suppressed")]) {
                return Err(usage(tool, "takes only --with-suppressed"));
            }
            if tool == "hel"
                && !matches!(
                    a.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
                    ["--dry-run"] | ["--dry-run", "--no-fetch"]
                )
            {
                return Err(usage(tool, "takes only --dry-run [--no-fetch]"));
            }
            if tool == "groom" && a.first().map(String::as_str) == Some("split-piece") {
                split_piece_args(prefix, &a[1..])?;
            }
            Ok(vec![Step::Tool {
                program,
                args: a.clone(),
                stdin: call.stdin.clone(),
            }])
        }
    }
}

/// `work fence <class>` — `czar-fence.sh`'s answer, given here so the czar needs no path
/// into the release: `act` exits 0, `shadow` (the default, and the answer when the stage
/// cannot be read) exits 1, anything else exits 2. The stage is this installation's own
/// `SPIRA_CZAR_STAGE_<CLASS>`, resolved by the broker — never the caller's environment.
pub fn fence_answer(class: &str, stage: Option<&str>) -> (i32, String) {
    if class.is_empty() || !class.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
        return (
            2,
            format!("czar-fence: class {class:?} is not a czar class"),
        );
    }
    let var = format!(
        "SPIRA_CZAR_STAGE_{}",
        class.to_ascii_uppercase().replace('-', "_")
    );
    match stage.unwrap_or("shadow") {
        "act" => (0, format!("czar-fence: {class} is act")),
        "shadow" => (
            1,
            format!("czar-fence: {class} is shadow — mutation refused ({var}=act to enable)"),
        ),
        other => (
            2,
            format!("czar-fence: unknown stage {other} in {var} (shadow or act)"),
        ),
    }
}

fn cmd_fence(rest: &[String]) -> (i32, String) {
    let call = split_reserved(rest);
    let [class] = call.args.as_slice() else {
        return usage("fence", "want <class>");
    };
    let var = format!(
        "SPIRA_CZAR_STAGE_{}",
        class.to_ascii_uppercase().replace('-', "_")
    );
    // One source of config (per Ryan 2026-10-05): the declared config-file value, never this
    // process's own environment.
    let stage = spira_config::process::cfg(&var).ok();
    fence_answer(class, stage.as_deref())
}

/// `groom split-piece <original-id> "<title>" [flags]`: the tail reaches `bd create`, so it
/// is held to the create flags a piece needs — never `-C`/`--db` or anything else bd takes.
fn split_piece_args(prefix: &str, a: &[String]) -> Result<(), (i32, String)> {
    let verb = "groom split-piece";
    bead_arg(prefix, verb, a, 0, "<original-id>")?;
    const VALUES: &[&str] = &[
        "--title",
        "-d",
        "--description",
        "-p",
        "--priority",
        "-t",
        "--type",
        "-l",
        "--labels",
    ];
    let (mut i, mut positional) = (1, 0);
    while i < a.len() {
        let t = a[i].as_str();
        if VALUES.contains(&t) {
            if i + 1 >= a.len() {
                return Err(usage(verb, &format!("{t} needs a value")));
            }
            i += 2;
        } else if t.starts_with('-') {
            return Err(usage(
                verb,
                &format!("{t:?} is not a create flag a split piece may pass"),
            ));
        } else {
            positional += 1;
            i += 1;
        }
    }
    if positional > 1 {
        return Err(usage(verb, "one positional <title> only"));
    }
    Ok(())
}

struct ListAsk<'a> {
    states: &'a [String],
    all: bool,
    filters: &'a [String],
    json: bool,
    full: bool,
    limit: Option<usize>,
}

fn lifecycle_list_args(states: &[String], all: bool) -> Vec<String> {
    let narrowing = if !states.is_empty() {
        vec![s("--state"), states.join(","), s("--cached")]
    } else if all {
        vec![s("--cached")]
    } else {
        vec![s("--live")]
    };
    std::iter::once(s("list"))
        .chain(narrowing)
        .chain(std::iter::once(s("--bare")))
        .collect()
}

/// `work list`: lifecycle state decides which beads, the SQL reader supplies what they say. A state
/// filter is the machine's; `--label`/`--title-contains` narrow by content in the reader, and the
/// two are intersected here so neither side's idea of "open" is consulted.
fn list_with_content(reader: &ReadFn, ask: ListAsk) -> (i32, String) {
    let ListAsk {
        states,
        all,
        filters,
        json,
        full,
        limit,
    } = ask;
    let narrowing = lifecycle_list_args(states, all);
    let (rc, rows) = crate::plane::read(&narrowing);
    if rc != 0 {
        return (rc, rows);
    }
    let rows: Vec<serde_json::Value> = serde_json::from_str(&rows).unwrap_or_default();
    let keep = |st: &str| {
        if !states.is_empty() {
            states.iter().any(|x| x == st)
        } else {
            all || !bead::BeadState::from_str(st).is_some_and(|b| b.is_terminal())
        }
    };
    let by_id: std::collections::HashMap<String, serde_json::Value> = rows
        .into_iter()
        .filter(|r| keep(r["state"].as_str().unwrap_or("")))
        .filter_map(|r| Some((r["bead_id"].as_str()?.to_string(), r)))
        .collect();
    let mut ids: Vec<&str> = by_id.keys().map(String::as_str).collect();
    ids.sort_unstable();
    let mut content: Vec<serde_json::Value> = Vec::new();
    for chunk in ids.chunks(LIST_ID_CHUNK) {
        if filters.is_empty() && !full {
            match crate::plan::fetch(chunk) {
                Ok(rows) => content.extend(rows),
                Err(e) => return (CANNOT_TELL, e),
            }
            continue;
        }
        match content_chunk(reader, chunk, filters, full) {
            Ok(rows) => content.extend(rows),
            Err(e) => return (CANNOT_TELL, e),
        }
    }
    let mut out = Vec::new();
    for mut c in content {
        let Some(lc) = c["id"].as_str().and_then(|id| by_id.get(id)).cloned() else {
            continue;
        };
        c["lifecycle_state"] = lc["state"].clone();
        c["lifecycle_holds"] = lc["holds"].clone();
        if let Some(h) = lc.get("holder").filter(|h| !h.is_null()) {
            c["assignee"] = h.clone();
        }
        out.push(c);
    }
    out.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    if let Some(n) = limit {
        out.truncate(n);
    }
    if json {
        if full {
            return (0, serde_json::to_string_pretty(&out).unwrap_or_default());
        }
        let rows: Vec<serde_json::Value> = out.iter().map(project_row).collect();
        return (0, serde_json::to_string(&rows).unwrap_or_default());
    }
    let lines: Vec<String> = out
        .iter()
        .map(|c| {
            format!(
                "{} {} {}",
                c["id"].as_str().unwrap_or("?"),
                c["lifecycle_state"].as_str().unwrap_or("?"),
                c["title"].as_str().unwrap_or("")
            )
        })
        .collect();
    (0, lines.join("\n"))
}

/// `work open-items`: the state index names the waiting items, one read by id says what they
/// are. Neither read walks history, and bd's `status` is never consulted.
pub(crate) fn open_items(
    list: &dyn Fn(&[String]) -> (i32, String),
    content: &ContentFn,
    changed_on: &ChangedFn,
    repo: &str,
    exclude: &[String],
    in_flight: bool,
    json: bool,
) -> (i32, String) {
    let states = if in_flight {
        "READY,REWORK,WORKING,SUBMITTED,CERTIFIED"
    } else {
        "READY,REWORK"
    };
    let (rc, rows) = list(&[
        s("list"),
        s("--state"),
        s(states),
        s("--repo"),
        s(repo),
        s("--bare"),
    ]);
    if rc != 0 {
        return (rc, rows);
    }
    let rows: Vec<serde_json::Value> = match serde_json::from_str(&rows) {
        Ok(r) => r,
        Err(e) => {
            return (
                CANNOT_TELL,
                format!("cannot tell: the lifecycle list was not JSON: {e}"),
            )
        }
    };
    let waiting: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|r| Some((r["bead_id"].as_str()?, r["state"].as_str()?)))
        .filter(|(id, _)| !exclude.iter().any(|x| x == id))
        .collect();
    let ids: Vec<&str> = waiting.iter().map(|(id, _)| *id).collect();
    let found = match content(&ids) {
        Ok(f) => f,
        Err(e) => return (CANNOT_TELL, e),
    };
    let by_id: std::collections::HashMap<&str, &serde_json::Value> = found
        .iter()
        .filter_map(|c| Some((c["id"].as_str()?, c)))
        .collect();
    let mut items = Vec::with_capacity(waiting.len());
    for (id, state) in waiting {
        let Some(c) = by_id.get(id) else {
            return (
                CANNOT_TELL,
                format!("cannot tell: {id} is {state} and the content store has no row for it"),
            );
        };
        let outcome = c["description"]
            .as_str()
            .and_then(|d| ::bead::section(d, "## Outcome"));
        let mut item = OpenItem {
            id,
            state,
            priority: c["priority"].as_i64(),
            title: c["title"].as_str(),
            outcome,
            branch: None,
            changed: None,
            changed_total: None,
            changed_error: None,
        };
        if matches!(state, "WORKING" | "SUBMITTED" | "CERTIFIED") {
            let labels: Vec<String> = c["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_string))
                .collect();
            match labels.iter().find_map(|l| l.strip_prefix("branch:")) {
                None => item.changed = Some(None),
                Some(branch) => {
                    item.branch = Some(branch.to_string());
                    match changed_on(branch) {
                        ChangedPaths::Paths { shown, total } => {
                            (item.changed, item.changed_total) = (Some(Some(shown)), Some(total))
                        }
                        ChangedPaths::NoRef => {
                            item.changed_error =
                                Some(format!("{branch} does not resolve to a commit"))
                        }
                        ChangedPaths::CannotTell(why) => item.changed_error = Some(why),
                    }
                }
            }
        }
        items.push(item);
    }
    if json {
        return (0, serde_json::to_string(&items).unwrap_or_default());
    }
    let lines: Vec<String> = items.iter().map(OpenItem::plain).collect();
    (0, lines.join("\n"))
}

pub(crate) type ContentFn<'a> = dyn Fn(&[&str]) -> Result<Vec<serde_json::Value>, String> + 'a;

/// Most paths an in-flight row lists; the rest are counted.
const CHANGED_PATHS_CAP: usize = 30;

#[derive(Debug, PartialEq)]
pub(crate) enum ChangedPaths {
    NoRef,
    Paths { shown: Vec<String>, total: usize },
    CannotTell(String),
}

pub(crate) type ChangedFn<'a> = dyn Fn(&str) -> ChangedPaths + 'a;

fn capped(all: Vec<String>) -> ChangedPaths {
    let total = all.len();
    ChangedPaths::Paths {
        shown: all.into_iter().take(CHANGED_PATHS_CAP).collect(),
        total,
    }
}

/// What every in-flight row reads its branch against: the checkout, its object store, and the landing commit.
struct Checkout {
    root: std::path::PathBuf,
    land: String,
    odb: crate::gitobj::Odb,
}

/// The branch `remote`'s cached default names, when it resolves.
fn cached_remote_head(root: &std::path::Path, remote: &str) -> Option<String> {
    let (_, common) = spira_config::git_refs::git_dirs(root)?;
    let head = std::fs::read_to_string(common.join(format!("refs/remotes/{remote}/HEAD"))).ok()?;
    let name = head.trim().strip_prefix("ref: refs/remotes/")?;
    spira_config::git_refs::sha_of(root, name).map(|_| name.to_string())
}

/// The landing ref's name, from ref files: the declared base, else the cached default of `origin`
/// or of the only remote, else the current branch of a checkout with no remote. Nothing here may
/// start a process.
fn landing_name(
    declared: Option<String>,
    repo: &str,
    root: &std::path::Path,
) -> Result<String, String> {
    use spira_config::git_refs::{head_branch, remotes, sha_of};
    if let Some(base) = declared.filter(|b| !b.is_empty()) {
        return match sha_of(root, &base) {
            Some(_) => Ok(base),
            None => Err(format!(
                "{repo}'s landing ref {base} does not resolve to a commit"
            )),
        };
    }
    let fallback = cached_remote_head(root, "origin").or_else(|| match remotes(root)?.as_slice() {
        [] => head_branch(root).filter(|b| sha_of(root, b).is_some()),
        [only] => cached_remote_head(root, only),
        _ => None,
    });
    fallback.ok_or_else(|| {
        format!("{repo} has no landing ref: it declares no base, and no remote default is cached for a ref-file read")
    })
}

fn landing_sha(
    reg: &spira_config::repos::Registry,
    repo: &str,
    root: &std::path::Path,
) -> Result<String, String> {
    let name = landing_name(reg.base(repo), repo, root)?;
    spira_config::git_refs::sha_of(root, &name)
        .ok_or_else(|| format!("{repo}'s landing ref {name} does not resolve to a commit"))
}

/// The landing ref `repo` declares or caches, read with no process, for what lc-serve answers itself.
pub(crate) fn declared_landing_ref(repo: &str) -> Result<String, String> {
    let home = spira_config::resolve::locate_home_for_process()?;
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let reg = spira_config::repos::Registry::from_env_checkout(env, std::path::Path::new(&home));
    let root = reg
        .root(repo)
        .map(std::path::PathBuf::from)
        .filter(|r| r.join(".git").exists())
        .ok_or_else(|| format!("{repo} has no checkout"))?;
    landing_name(reg.base(repo), repo, &root)
}

/// The checkout and landing commit in-flight rows read their branches against, or why there are none.
fn changed_checkout(repo: &str) -> Result<Checkout, String> {
    let home = spira_config::resolve::locate_home_for_process()
        .map_err(|_| "the harness home could not be resolved".to_string())?;
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let reg = spira_config::repos::Registry::from_env(env, std::path::Path::new(&home));
    let root = std::path::PathBuf::from(
        reg.root(repo)
            .ok_or_else(|| format!("{repo} has no checkout"))?,
    );
    let land = landing_sha(&reg, repo, &root)?;
    let odb = crate::gitobj::Odb::open(&root)
        .map_err(|e| format!("{repo}'s git objects cannot be read: {e}"))?;
    Ok(Checkout { root, land, odb })
}

fn changed_in(checkout: &Checkout, branch: &str) -> ChangedPaths {
    use spira_config::git_refs::{read_ref_in, Ref};
    let tip = match read_ref_in(&checkout.root, branch) {
        Ref::Sha(sha) => sha,
        Ref::Absent => return ChangedPaths::NoRef,
        Ref::Object(_) | Ref::Unknown => {
            return ChangedPaths::CannotTell(format!(
                "{branch} is not a branch ref whose commit can be read from the ref files"
            ))
        }
    };
    match checkout.odb.changed_since_fork(&checkout.land, &tip) {
        Ok(all) => capped(all),
        Err(why) => ChangedPaths::CannotTell(format!("{branch}: {why}")),
    }
}

#[derive(serde::Serialize)]
struct OpenItem<'a> {
    id: &'a str,
    state: &'a str,
    priority: Option<i64>,
    title: Option<&'a str>,
    outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<String>,
    /// `Some(None)` is an in-flight item with no branch label; it serialises as null.
    #[serde(skip_serializing_if = "Option::is_none")]
    changed: Option<Option<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed_total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed_error: Option<String>,
}

impl OpenItem<'_> {
    fn plain(&self) -> String {
        let priority = self.priority.map_or("?".to_string(), |p| p.to_string());
        let head = format!(
            "{} {} P{priority} {}",
            self.id,
            self.state,
            self.title.unwrap_or("")
        );
        let head = self
            .outcome
            .iter()
            .flat_map(|o| o.lines())
            .fold(head, |out, line| out + "\n    " + line);
        let line = match (&self.branch, &self.changed, &self.changed_error) {
            (_, _, Some(why)) => format!("Changed: cannot tell: {why}"),
            (Some(branch), Some(Some(paths)), _) if paths.is_empty() => {
                format!("Changed on {branch}: nothing yet")
            }
            (Some(branch), Some(Some(paths)), _) => {
                let more = self
                    .changed_total
                    .filter(|t| *t > paths.len())
                    .map_or(String::new(), |t| {
                        format!(" … and {} more", t - paths.len())
                    });
                format!("Changed on {branch}: {}{more}", paths.join(", "))
            }
            (None, Some(_), _) => "Changed: no branch".to_string(),
            _ => return head,
        };
        format!("{head}\n    {line}")
    }
}

/// One id chunk of `work list`'s content rows, read as SQL on the reader's held connection.
fn content_chunk(
    reader: &ReadFn,
    chunk: &[&str],
    filters: &[String],
    full: bool,
) -> Result<Vec<serde_json::Value>, String> {
    let mut args = vec![
        s("list"),
        s("--all"),
        s("--limit"),
        s("0"),
        s("--id"),
        chunk.join(","),
    ];
    args.extend(filters.iter().cloned());
    if !full {
        args.push(s("--brief"));
    }
    let rows = reader(&args).map_err(|e| format!("cannot tell: {}", e.text()))?;
    serde_json::from_str(rows.trim())
        .map_err(|e| format!("cannot tell: the reader's list was not JSON: {e}"))
}

/// The content reader a read step asks: production's is the one held SQL connection.
type ReadFn<'a> = dyn Fn(&[String]) -> Result<String, content_sql::Failure> + 'a;

fn served_read(args: &[String]) -> Result<String, content_sql::Failure> {
    content_sql::served()
        .map_err(content_sql::Failure::Store)?
        .read(args)
}

/// The steps that read bead content, answered by `reader`; no `bd` process, no fallback to one.
fn run_read(step: Step, reader: &ReadFn) -> (i32, String) {
    let cannot = |e: content_sql::Failure| (CANNOT_TELL, format!("cannot tell: {}", e.text()));
    match step {
        Step::Read { id, json: false } => cmd_show(&id),
        Step::Read { id, json: true } => reader(&[s("show"), id]).map_or_else(cannot, |t| (0, t)),
        Step::Search { query, limit, json } => {
            let mut args = vec![s("search"), query];
            if let Some(n) = limit {
                args.extend([s("--limit"), n]);
            }
            let rows = match reader(&args) {
                Ok(t) => t,
                Err(e) => return cannot(e),
            };
            if json {
                return (0, rows);
            }
            let Ok(found) = serde_json::from_str::<Vec<serde_json::Value>>(rows.trim()) else {
                return (
                    CANNOT_TELL,
                    "cannot tell: the reader's search was not JSON".to_string(),
                );
            };
            let lines: Vec<String> = found
                .iter()
                .map(|b| {
                    format!(
                        "{} P{} {}",
                        b["id"].as_str().unwrap_or("?"),
                        b["priority"]
                            .as_i64()
                            .map_or("?".to_string(), |p| p.to_string()),
                        b["title"].as_str().unwrap_or("")
                    )
                })
                .collect();
            (0, lines.join("\n"))
        }
        Step::OpenItems {
            repo,
            exclude,
            in_flight,
            json,
        } => {
            let checkout = match in_flight.then(|| changed_checkout(&repo)).transpose() {
                Ok(c) => c,
                Err(why) => return (CANNOT_TELL, format!("cannot tell: {why}")),
            };
            let changed = |branch: &str| {
                checkout
                    .as_ref()
                    .map_or(ChangedPaths::NoRef, |c| changed_in(c, branch))
            };
            open_items(
                &crate::plane::read,
                &crate::plan::fetch_described,
                &changed,
                &repo,
                &exclude,
                in_flight,
                json,
            )
        }
        Step::LcList {
            states,
            all,
            filters,
            json,
            full,
            limit,
        } => list_with_content(
            reader,
            ListAsk {
                states: &states,
                all,
                filters: &filters,
                json,
                full,
                limit,
            },
        ),
        other => (CANNOT_TELL, format!("work: {other:?} is not a read")),
    }
}

/// What `work list --json` carries per bead unless `--full`: the fields a lister decides on.
/// Descriptions, notes and comments are `work read`'s; a whole-store dump of them is what
/// made the reply cost dolt time for every caller.
const LIST_PROJECTION: &[&str] = &[
    "id",
    "title",
    "priority",
    "issue_type",
    "labels",
    "assignee",
    "lifecycle_state",
    "lifecycle_holds",
];

fn project_row(row: &serde_json::Value) -> serde_json::Value {
    LIST_PROJECTION
        .iter()
        .filter_map(|k| row.get(*k).map(|v| (k.to_string(), v.clone())))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// Ids per reader `list --id`: it is asked only for the beads the lifecycle kept, never the whole store.
const LIST_ID_CHUNK: usize = 400;

/// The kinds mail has a template for; a test holds this equal to `spira/mail/kinds`.
const MAIL_KINDS: &[&str] = &["alert", "decision", "event", "note", "question", "suit"];

/// An ask citing a bead no lifecycle row names is refused by name, never delivered.
fn uncited_bead(args: &[String]) -> Option<(i32, String)> {
    if args.iter().any(|a| a == "--dry-run") {
        return None;
    }
    let at = args.iter().position(|a| a == "--bead")?;
    let bead = args.get(at + 1)?;
    match crate::plane::bead(bead) {
        Ok(Some(_)) => None,
        Ok(None) => Some((
            REFUSED,
            format!("refused: work ask --bead {bead}: no such bead; nothing was sent"),
        )),
        Err(e) => Some((
            CANNOT_TELL,
            format!("cannot tell: whether {bead} exists ({e:?}); nothing was sent"),
        )),
    }
}

fn say_pass(rune: &str, session: String) -> (i32, String) {
    let pass = spira_pub::persona::Pass::Finished {
        at: spira_config::vtime::now_epoch(),
        session,
    };
    let said = spira_pub::Publisher::new("work-pass")
        .and_then(|p| spira_pub::persona::say(&p, rune, &pass));
    let topic = spira_pub::persona::topic(rune);
    match said {
        Ok(()) => (0, format!("pass finished: said on {topic}\n")),
        Err(e) => (
            CANNOT_TELL,
            format!("cannot tell: {topic} was not said ({e}); run `work pass-done` again"),
        ),
    }
}

/// `work file`'s switch: a filing `bead.sh` refused is answered as [`drafts::Filing::Refused`],
/// which a caller can tell from a call that failed.
const ANSWER_REFUSAL: &str = "--answer-refusal";

/// What a `bead.sh file` run is answered as when its guards refused it (exit 2).
fn refusal_answer((code, out): &(i32, String)) -> Option<String> {
    (*code == 2).then(|| drafts::Filing::Refused(out.trim().to_string()).encode())
}

fn cmd_lane(bound: &str, verb: &str, rest: &[String]) -> (i32, String) {
    let call = split_reserved(rest);
    let prefix = match crate::cutover::row_prefix() {
        Ok(p) => p,
        Err(e) => return (CANNOT_TELL, format!("cannot tell: work {verb}: {e}")),
    };
    let steps = match plan(&prefix, verb, bound, &call) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let actor = call.actor.as_deref().unwrap_or("dwarf");
    let answers_refusal = verb == "file" && call.args.iter().any(|a| a == ANSWER_REFUSAL);
    let mut out = String::new();
    for step in steps {
        let (code, text) = match step {
            Step::Bd { args, stdin } => match crate::bd::run_stdin(&args, stdin.as_deref()) {
                Ok(t) => (0, t),
                Err(e) => (CANNOT_TELL, format!("cannot tell: {e}")),
            },
            read @ (Step::Read { .. }
            | Step::Search { .. }
            | Step::LcList { .. }
            | Step::OpenItems { .. }) => run_read(read, &served_read),
            Step::Tool {
                program,
                args,
                stdin,
            } => {
                // mail, by name; SPIRA_MAIL_SH is the harness-wide binary-override seam.
                let prog = if program == "mail" {
                    std::env::var("SPIRA_MAIL_SH").unwrap_or_else(|_| s("mail"))
                } else {
                    s(program)
                };
                // A `bead.sh` that cannot be found exits 2 as well and is no refusal.
                let found = !answers_refusal || spira_config::release_env::tool(program).is_ok();
                let ran = crate::bd::tool(&prog, &args, stdin.as_deref(), actor, TOOL_SECS);
                if answers_refusal && found {
                    if let Some(refused) = refusal_answer(&ran) {
                        return (0, refused);
                    }
                }
                ran
            }
            Step::Ask {
                args,
                stdin,
                classify_as,
            } => {
                if let Some(refusal) = uncited_bead(&args) {
                    return (refusal.0, out + &refusal.1);
                }
                let prog = std::env::var("SPIRA_MAIL_SH").unwrap_or_else(|_| s("mail"));
                crate::bd::tool_env_noisy(
                    &prog,
                    &args,
                    Some(&stdin),
                    actor,
                    TOOL_SECS,
                    &[("BEAD_ID", &classify_as)],
                )
            }
            Step::AskHold { bead, question } => {
                let hold = BeadEventKind::Hold {
                    kind: HoldKind::Ask,
                    cause: HoldCause::OperatorQuestion,
                    detail: Some(question),
                };
                match apply_ask_hold(&bead, actor, hold) {
                    (0, _) => (0, format!("question delivered; {bead} is held (ask) until it is answered\n")),
                    (code, e) => (
                        code,
                        format!("the question WAS delivered (do not ask again), but the ask hold on {bead} was not applied: {e}"),
                    ),
                }
            }
            Step::PassDone { rune, session } => say_pass(rune, session),
            Step::CreateRow { repo } => {
                let new_id = out.trim().to_string();
                match crate::plane::call(&[s("create-bead"), new_id.clone(), s("--ready"), s("--repo"), repo]) {
                    (0, _) => (0, String::new()),
                    (_, e) => (
                        CANNOT_TELL,
                        format!("LIFECYCLE: {new_id} was filed but has NO lifecycle row and cannot be claimed (do not file it again): {e}"),
                    ),
                }
            }
        };
        out.push_str(&text);
        if code != 0 {
            return (code, out);
        }
    }
    (0, out.trim_end_matches('\n').to_string())
}

#[cfg(test)]
mod tests {

    fn filing<'a>() -> super::Filing<'a> {
        super::Filing {
            verb: "file-followup",
            actor: "builder",
            title: "Fix x",
            persona: "builder",
            repo: "spira",
            bound: "sp-b0",
            after_landing: false,
            prerequisite: false,
            body: Some("## Build\nthe thing\n"),
            priority: Some(3),
            statement: None,
            issue: crate::bd::Issue::Unstated,
            review_issue: None,
        }
    }

    /// The priority the injected filer receives when `args` are filed, and the note recorded after.
    fn filed_with(verb: &'static str, args: &[&str]) -> Result<(Option<i64>, Vec<String>), String> {
        let args: Vec<String> = args.iter().map(|x| x.to_string()).collect();
        let rank = super::followup_rank(verb, &args, || Ok("sp".into())).map_err(|(_, why)| why)?;
        let f = super::Filing {
            verb,
            priority: rank.as_ref().map(|r| r.priority),
            statement: rank.as_ref().and_then(|r| r.statement.as_deref()),
            ..filing()
        };
        let seen = std::cell::Cell::new(None);
        let mut notes = vec![];
        let (code, id) = super::file_and_bind(
            &f,
            |f, _, _, _| {
                seen.set(f.priority);
                Ok("sp-new".to_string())
            },
            |on, text| {
                notes.push(format!("{on}: {text}"));
                Ok(())
            },
            |_| (0, String::new()),
            |_, _| Ok(()),
            |_, _| Ok(()),
        );
        assert_eq!(code, 0, "{id}");
        Ok((seen.get(), notes))
    }

    #[test_id(t44nj10)]
    #[test]
    fn a_followup_with_no_statement_files_at_p3_and_p4_needs_none() {
        assert_eq!(filed_with("file-followup", &["t"]), Ok((Some(3), vec![])));
        assert_eq!(
            filed_with("file-followup", &["t", "--priority", "3"]),
            Ok((Some(3), vec![]))
        );
        assert_eq!(
            filed_with("file-followup", &["t", "--priority", "4"]),
            Ok((Some(4), vec![]))
        );
    }

    #[test_id(tlwok9q)]
    #[test]
    fn a_statement_without_a_priority_files_at_p2_and_is_noted_on_the_new_item() {
        let noted = |s: &str| vec![format!("sp-new: Filed at P2 by builder from sp-b0: {s}")];
        assert_eq!(
            filed_with(
                "file-followup",
                &["t", "--blocks", "blocks sp-b9, from landing"]
            ),
            Ok((Some(2), noted("blocks: blocks sp-b9, from landing")))
        );
        assert_eq!(
            filed_with("file-followup", &["t", "--defect", "login fails"]),
            Ok((Some(2), noted("defect: login fails")))
        );
    }

    #[test_id(t5kv179)]
    #[test]
    fn a_priority_above_p3_without_a_statement_is_refused_naming_both_flags_and_the_default() {
        for p in ["0", "1", "P2"] {
            let why = filed_with("file-followup", &["t", "--priority", p]).unwrap_err();
            assert!(
                why.contains("--blocks")
                    && why.contains("--defect")
                    && why.contains("files at P3")
                    && why.contains("nothing was filed"),
                "{why}"
            );
        }
        let (code, out) = super::cmd_file(
            "sp-b0",
            &["t".to_string(), "--priority".into(), "1".into()],
            "file-followup",
        );
        assert_eq!(code, super::REFUSED, "{out}");
    }

    #[test_id(tscfq9w)]
    #[test]
    fn a_blocks_statement_naming_no_bead_is_refused_and_a_flag_needs_a_value() {
        let why = filed_with("file-followup", &["t", "--blocks", "the landing pass"]).unwrap_err();
        assert!(why.contains("names no bead id"), "{why}");
        for args in [["t", "--defect"], ["t", "--blocks"], ["t", "--priority"]] {
            assert!(
                filed_with("file-followup", &args)
                    .unwrap_err()
                    .contains("needs a value"),
                "{args:?}"
            );
        }
        assert!(filed_with("file-followup", &["t", "--priority", "9"]).is_err());
    }

    #[test_id(tlz7vqj)]
    #[test]
    fn a_blocks_statement_is_judged_by_the_configured_prefix_which_only_it_reads() {
        let rank = |args: &[&str], prefix: Result<&str, &str>| {
            let args: Vec<String> = args.iter().map(|x| x.to_string()).collect();
            super::followup_rank("file-followup", &args, || {
                prefix.map(str::to_string).map_err(str::to_string)
            })
        };
        assert!(rank(&["t", "--blocks", "blocks zz-b9."], Ok("zz")).is_ok());
        let (code, why) = rank(&["t", "--blocks", "blocks sp-b9"], Ok("zz")).unwrap_err();
        assert!(
            code == super::REFUSED && why.contains("names no bead id"),
            "({code}) {why}"
        );
        let (code, why) = rank(
            &["t", "--blocks", "blocks zz-b9"],
            Err("spira.id_prefix is unreadable"),
        )
        .unwrap_err();
        assert!(
            code == super::CANNOT_TELL && why.contains("spira.id_prefix"),
            "({code}) {why}"
        );
        assert!(rank(
            &["t", "--defect", "login fails"],
            Err("spira.id_prefix is unreadable")
        )
        .is_ok());
    }

    #[test_id(tlxnxhu)]
    #[test]
    fn a_split_takes_no_priority_and_none_of_the_followup_rules() {
        assert_eq!(filed_with("split", &["t"]), Ok((None, vec![])));
        assert_eq!(
            filed_with("split", &["t", "--priority", "1", "--blocks", "nothing"]),
            Ok((None, vec![]))
        );
    }

    #[test_id(tyb9457)]
    #[test]
    fn a_followup_whose_binding_fails_after_filing_still_carries_its_statement() {
        let f = super::Filing {
            actor: "pilgrim",
            priority: Some(1),
            statement: Some("defect: x"),
            ..filing()
        };
        for (registered, edge) in [
            ((2, "down".to_string()), Ok(())),
            ((0, String::new()), Err("no".to_string())),
        ] {
            let mut notes = vec![];
            let (code, out) = super::file_and_bind(
                &f,
                |_, _, _, _| Ok("sp-new".to_string()),
                |on, text| {
                    notes.push(format!("{on}: {text}"));
                    Ok(())
                },
                |_| registered,
                |_, _| Ok(()),
                |_, _| edge,
            );
            assert_eq!(code, super::CANNOT_TELL, "{out}");
            assert_eq!(
                notes,
                ["sp-new: Filed at P1 by pilgrim from sp-b0: defect: x"],
                "{out}"
            );
        }
    }

    #[test_id(tt65k9o)]
    #[test]
    fn a_statement_that_cannot_be_noted_still_binds_the_item_and_says_not_to_file_again() {
        let f = super::Filing {
            priority: Some(1),
            statement: Some("defect: x"),
            ..filing()
        };
        let mut registered = false;
        let (code, out) = super::file_and_bind(
            &f,
            |_, _, _, _| Ok("sp-new".to_string()),
            |_, _| Err("boom".into()),
            |_| {
                registered = true;
                (0, String::new())
            },
            |_, _| Ok(()),
            |_, _| Ok(()),
        );
        assert_eq!(code, super::CANNOT_TELL);
        assert!(
            registered
                && out.starts_with("sp-new\n")
                && out.contains("do not file it again")
                && out.contains("boom"),
            "{out}"
        );
    }

    #[test_id(t8eduz9)]
    #[test]
    fn a_followup_in_a_skuld_lane_files_a_skuld_request_and_waits_on_it() {
        let filed = std::cell::RefCell::new(Vec::new());
        let edges = std::cell::RefCell::new(Vec::new());
        let issues = std::cell::RefCell::new(Vec::new());
        let (code, out) = super::review_followup(
            &super::Filing {
                review_issue: Some("github:o/r#7"),
                ..filing()
            },
            "sp-f1",
            |t, b, issue| {
                filed.borrow_mut().push((t.to_string(), b.to_string()));
                issues.borrow_mut().push(issue.map(str::to_string));
                Ok("sp-r1".to_string())
            },
            |blocked, blocker| {
                edges
                    .borrow_mut()
                    .push((blocked.to_string(), blocker.to_string()));
                Ok(())
            },
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(*issues.borrow(), [Some("github:o/r#7".to_string())]);
        assert_eq!(out.lines().next(), Some("sp-f1"));
        assert!(out.lines().nth(1).unwrap().contains("sp-r1"));
        assert!(filed.borrow()[0].1.contains("### Draft: Fix x\n\n"));
        assert!(filed.borrow()[0]
            .1
            .contains("work open-items --repo spira --in-flight --exclude sp-f1\n"));
        assert_eq!(
            *edges.borrow(),
            vec![("sp-f1".to_string(), "sp-r1".to_string())]
        );
    }

    struct Reviewed {
        out: (i32, String),
        titles: Vec<String>,
        issues: Vec<Option<String>>,
        edges: Vec<(String, String)>,
    }

    /// Runs the review decision for a successful filing of `sp-f1`.
    fn reviewed(f: &super::Filing, requires_skuld: bool) -> Reviewed {
        let (mut titles, mut edges, mut issues) = (Vec::new(), Vec::new(), Vec::new());
        let out = super::review_filed(
            f,
            (0, "sp-f1".to_string()),
            || requires_skuld,
            |t, _, issue| {
                titles.push(t.to_string());
                issues.push(issue.map(str::to_string));
                Ok("sp-r1".to_string())
            },
            |blocked, blocker| {
                edges.push((blocked.to_string(), blocker.to_string()));
                Ok(())
            },
        );
        Reviewed {
            out,
            titles,
            issues,
            edges,
        }
    }

    #[test_id(tqzpdl0)]
    #[test]
    fn a_split_in_a_skuld_lane_files_one_skuld_request_and_the_piece_waits_on_it() {
        for prerequisite in [false, true] {
            let f = super::Filing {
                verb: "split",
                prerequisite,
                priority: None,
                issue: crate::bd::Issue::Named("github:o/r#8"),
                review_issue: Some("github:o/r#8"),
                ..filing()
            };
            let Reviewed {
                out: (code, out),
                titles,
                issues,
                edges,
            } = reviewed(&f, true);
            assert_eq!(code, 0, "{out}");
            assert_eq!(issues, [Some("github:o/r#8".to_string())]);
            assert_eq!(out.lines().next(), Some("sp-f1"));
            assert_eq!(titles, ["Draft sp-f1: Fix x"], "{out}");
            assert_eq!(edges, [("sp-f1".to_string(), "sp-r1".to_string())], "{out}");
        }
    }

    #[test_id(tygdp9b)]
    #[test]
    fn a_followup_with_no_issue_is_reviewed_under_its_filers_issue_or_none() {
        let stated =
            |issue, no_issue, held| super::issue_stated("file-followup", issue, no_issue, held);
        let kept = |piece: Option<&str>, review: Option<&str>| super::Stated {
            piece: piece.map(str::to_string),
            review: review.map(str::to_string),
        };
        assert_eq!(
            stated(None, false, Some("github:o/r#8")),
            Ok(kept(None, Some("github:o/r#8")))
        );
        assert_eq!(stated(None, false, Some("sp-x")), Ok(kept(None, None)));
        assert_eq!(
            stated(None, true, Some("github:o/r#8")),
            Ok(kept(None, Some("github:o/r#8")))
        );
        assert_eq!(
            stated(Some("github:o/r#7"), false, Some("github:o/r#8")),
            Ok(kept(Some("github:o/r#7"), Some("github:o/r#7")))
        );
        assert!(stated(Some("o/r#7"), false, None)
            .unwrap_err()
            .contains("--issue"));
        assert!(stated(Some("github:o/r#7"), true, None)
            .unwrap_err()
            .contains("--no-issue"));
    }

    #[test_id(tzksjvw)]
    #[test]
    fn a_no_issue_filing_passes_no_issue_on_and_a_silent_one_passes_nothing() {
        use crate::bd::Issue;
        assert_eq!(super::piece_issue(None, true), Issue::Absent);
        assert_eq!(super::piece_issue(None, false), Issue::Unstated);
        assert_eq!(
            super::piece_issue(Some("github:o/r#7"), false),
            Issue::Named("github:o/r#7")
        );
    }

    #[test_id(t3zhlo5)]
    #[test]
    fn a_split_piece_carries_its_split_beads_issue_and_refuses_a_different_statement() {
        let stated =
            |issue, no_issue| super::issue_stated("split", issue, no_issue, Some("github:o/r#8"));
        let piece = Ok(super::Stated {
            piece: Some("github:o/r#8".into()),
            review: Some("github:o/r#8".into()),
        });
        assert_eq!(stated(None, false), piece);
        assert_eq!(stated(Some("github:o/r#8"), false), piece);
        let why = stated(Some("github:o/r#7"), false).unwrap_err();
        assert!(
            why.contains("github:o/r#7") && why.contains("github:o/r#8"),
            "{why}"
        );
        let why = stated(None, true).unwrap_err();
        assert!(
            why.contains("--no-issue") && why.contains("github:o/r#8"),
            "{why}"
        );
        assert_eq!(
            super::issue_stated("split", Some("github:o/r#7"), false, None),
            Ok(super::Stated {
                piece: Some("github:o/r#7".into()),
                review: Some("github:o/r#7".into())
            })
        );
        assert_eq!(
            super::issue_stated("split", None, true, None),
            Ok(super::Stated {
                piece: None,
                review: None
            })
        );
    }

    #[test_id(t3lhkbc)]
    #[test]
    fn a_split_in_a_lane_without_the_skuld_requirement_files_no_review() {
        let Reviewed {
            out, titles, edges, ..
        } = reviewed(
            &super::Filing {
                verb: "split",
                priority: None,
                ..filing()
            },
            false,
        );
        assert_eq!(out, (0, "sp-f1".to_string()));
        assert!(
            titles.is_empty() && edges.is_empty(),
            "{titles:?} {edges:?}"
        );
    }

    #[test_id(tlksdsa)]
    #[test]
    fn a_filing_that_did_not_succeed_is_answered_unchanged_and_files_no_review() {
        let failed = (
            super::CANNOT_TELL,
            "sp-f1 was filed but has NO lifecycle row".to_string(),
        );
        let out = super::review_filed(
            &super::Filing {
                verb: "split",
                ..filing()
            },
            failed.clone(),
            || true,
            |_, _, _| panic!("no review"),
            |_, _| panic!("no edge"),
        );
        assert_eq!(out, failed);
    }

    #[test_id(tuc3jn0)]
    #[test]
    fn a_failed_review_filing_names_the_followup_and_says_not_to_file_it_again() {
        let (code, out) = super::review_followup(
            &filing(),
            "sp-f1",
            |_, _, _| Err("boom".into()),
            |_, _| Ok(()),
        );
        assert_eq!(code, super::CANNOT_TELL);
        assert!(
            out.contains("sp-f1") && out.contains("do not file it again"),
            "{out}"
        );
    }

    #[test_id(tp9c9mm)]
    #[test]
    fn a_lane_without_the_skuld_key_files_one_bead() {
        let tmp = testkit::TempDir::new("lane-home");
        let home = tmp.path().to_path_buf();
        let runes = spira_config::runes::runes_dir(&home);
        std::fs::create_dir_all(&runes).unwrap();
        std::fs::write(runes.join("plain.rune"), "RUNE_LABELS=x\n").unwrap();
        std::fs::write(runes.join("strict.rune"), "RUNE_REQUIRES_SKULD=1\n").unwrap();
        assert!(!super::lane_requires_skuld_in(&home, "plain"));
        assert!(super::lane_requires_skuld_in(&home, "strict"));
    }

    /// What the request's own session wrote, `text` as one `work note`.
    fn of(text: &str) -> ::bead::Session {
        drafts::notes::Notebook::session(&[text]).read()
    }

    fn deps() -> Vec<(String, String)> {
        vec![("sp-f1".to_string(), "Fix x".to_string())]
    }

    #[test_id(t3yn5fy)]
    #[test]
    fn done_on_a_review_refuses_with_the_exit_when_no_draft_matches() {
        let (code, out) = super::apply_reviews(
            "sp-r1",
            None,
            &deps(),
            &of("### Draft: Other\n\nbody\n"),
            no_item,
            |_, _| panic!("no amend"),
            |_, _| panic!("no note"),
            no_supersede,
            |_, _| panic!("no record"),
        )
        .unwrap();
        assert_eq!(code, super::REFUSED);
        assert!(
            out.contains("### Draft: Fix x")
                && out.contains("### Amend <survivor-id>: Fix x")
                && out.contains("work note -"),
            "{out}"
        );
    }

    #[test_id(tx6bpmv)]
    #[test]
    fn done_on_a_review_amends_the_dependent_with_the_draft_and_notes_its_open_line() {
        let amended = std::cell::RefCell::new(Vec::new());
        let noted = std::cell::RefCell::new(Vec::new());
        let recorded = std::cell::RefCell::new(Vec::new());
        let notes = "### Draft: Fix x\n\n## Build\nbetter\nOpen: which?; default: a\n";
        let out = super::apply_reviews(
            "sp-r1",
            None,
            &deps(),
            &of(notes),
            no_item,
            |id, b| {
                amended.borrow_mut().push((id.to_string(), b.to_string()));
                Ok(())
            },
            |id, t| {
                noted.borrow_mut().push((id.to_string(), t.to_string()));
                Ok(())
            },
            no_supersede,
            |id, kv| {
                recorded.borrow_mut().push((id.to_string(), kv.to_string()));
                Ok(())
            },
        );
        assert!(out.is_none());
        let key = format!(
            "{}=sp-f1",
            ::bead::draft_key(::bead::DraftMark::Filed, "Fix x")
        );
        assert_eq!(*recorded.borrow(), vec![("sp-r1".to_string(), key)]);
        assert_eq!(
            *amended.borrow(),
            vec![(
                "sp-f1".to_string(),
                "Drafted by Skuld: sp-r1\n\n## Build\nbetter\n".to_string()
            )]
        );
        assert_eq!(
            *noted.borrow(),
            vec![("sp-f1".to_string(), "Open: which?; default: a".to_string())]
        );
    }

    #[test_id(tb2g1xm)]
    #[test]
    fn done_on_a_review_whose_record_fails_leaves_the_request_working_with_the_body_replaced() {
        let replaced = std::cell::RefCell::new(Vec::new());
        let (code, out) = super::apply_reviews(
            "sp-r1",
            None,
            &deps(),
            &of("### Draft: Fix x\n\nb\n"),
            no_item,
            |id, b| {
                replaced.borrow_mut().push((id.to_string(), b.to_string()));
                Ok(())
            },
            |_, _| Ok(()),
            no_supersede,
            |_, _| Err("busy".into()),
        )
        .unwrap();
        assert_eq!(code, super::CANNOT_TELL);
        assert!(out.contains("WORKING") && out.contains("busy"), "{out}");
        assert_eq!(
            *replaced.borrow(),
            vec![(
                "sp-f1".to_string(),
                "Drafted by Skuld: sp-r1\n\nb\n".to_string()
            )]
        );
    }

    #[test_id(tv5jvx6)]
    #[test]
    fn done_on_a_review_whose_amend_fails_leaves_the_request_working() {
        let (code, out) = super::apply_reviews(
            "sp-r1",
            None,
            &deps(),
            &of("### Draft: Fix x\n\nb\n"),
            no_item,
            |_, _| Err("no".into()),
            |_, _| Ok(()),
            no_supersede,
            |_, _| panic!("no record"),
        )
        .unwrap();
        assert_eq!(code, super::CANNOT_TELL);
        assert!(out.contains("WORKING"), "{out}");
    }

    /// The world a request's notes are applied to: bodies, holds, notes and the request's metadata.
    #[derive(Default)]
    struct Held {
        bodies: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
        held: std::cell::RefCell<std::collections::BTreeSet<String>>,
        /// The reason of each item's manual hold.
        reasons: std::cell::RefCell<std::collections::BTreeMap<String, String>>,
        noted: std::cell::RefCell<Vec<(String, String)>>,
        passes: std::cell::RefCell<Vec<(String, String)>>,
        /// Items that are not express where `express` is set.
        not_express: std::cell::RefCell<std::collections::BTreeSet<String>>,
        metadata: std::cell::RefCell<serde_json::Map<String, serde_json::Value>>,
        recorded: std::cell::RefCell<Vec<String>>,
        release_fails: std::cell::Cell<bool>,
        /// Held under a manual hold that is not the source check's, which no release lifts.
        other_held: std::collections::BTreeSet<String>,
        superseded: std::cell::RefCell<Vec<String>>,
        record_fails: std::cell::Cell<bool>,
        claimed: std::cell::RefCell<std::collections::BTreeSet<String>>,
        dropped: std::collections::BTreeSet<String>,
        express: bool,
        /// The bead `sp-f1` was filed from, `sp-b`: its state, Ready unless given, and what it
        /// waits on.
        filer_state: Option<bead::BeadState>,
        filer_waits_on: Vec<String>,
        /// The edges as (id, target, kind).
        edges: std::cell::RefCell<Vec<(String, String, String)>>,
        /// The unhold a settled request makes fails once.
        unhold_fails: std::cell::Cell<bool>,
        /// The request is not done yet.
        working: bool,
        replaced: std::cell::Cell<usize>,
    }

    impl ::bead::settle::Releasing for Held {
        fn live(&self) -> Result<String, String> {
            let reasons = self.reasons.borrow();
            let rows: Vec<serde_json::Value> = self
                .held
                .borrow()
                .iter()
                .filter_map(|id| Some((id, reasons.get(id)?)))
                .map(|(id, why)| serde_json::json!({"bead_id": id, "manual_hold": {"detail": why}}))
                .collect();
            Ok(serde_json::Value::from(rows).to_string())
        }
        fn successors(&self, _: &str) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn noted(&self, id: &str, text: &str) -> Result<bool, String> {
            Ok(self.noted.borrow().contains(&(id.into(), text.into())))
        }
        fn note(&self, id: &str, text: &str) -> Result<(), String> {
            let line = (id.to_string(), text.to_string());
            if !self.noted.borrow().contains(&line) {
                self.noted.borrow_mut().push(line);
            }
            Ok(())
        }
        fn rehold(&self, id: &str, why: String) -> Result<(), String> {
            super::Applying::set_manual_hold(self, id, why)
        }
        fn unhold(&self, id: &str) -> Result<(), String> {
            if self.unhold_fails.replace(false) {
                return Err("the store is away".into());
            }
            self.held.borrow_mut().remove(id);
            Ok(())
        }
    }

    impl super::Applying for Held {
        fn ended(&self, _: &str) -> Result<bool, String> {
            Ok(!self.working)
        }
        fn item(&self, id: &str) -> Result<super::Item, String> {
            let filer = id == "sp-b";
            Ok(super::Item {
                state: Some(match self.filer_state {
                    Some(s) if filer => s,
                    _ if self.claimed.borrow().contains(id) => bead::BeadState::Working,
                    _ if self.dropped.contains(id) => bead::BeadState::Dropped,
                    _ => bead::BeadState::Ready,
                }),
                superseded_by: None,
                repo: Some("spira".to_string()),
                title: format!("title of {id}"),
                waits_on: if filer {
                    self.filer_waits_on.clone()
                } else {
                    Vec::new()
                },
            })
        }
        fn edges(&self, id: &str) -> Result<Vec<(String, String)>, String> {
            Ok(self
                .edges
                .borrow()
                .iter()
                .filter(|(from, ..)| from == id)
                .map(|(_, on, kind)| (on.clone(), kind.clone()))
                .collect())
        }
        fn unlink(&self, id: &str, on: &str) -> Result<(), String> {
            self.edges
                .borrow_mut()
                .retain(|(from, to, _)| from != id || to != on);
            Ok(())
        }
        fn block(&self, id: &str, on: &str) -> Result<(), String> {
            self.edges
                .borrow_mut()
                .push((id.into(), on.into(), "blocks".into()));
            Ok(())
        }
        fn replace(&self, id: &str, body: &str) -> Result<(), String> {
            self.replaced.set(self.replaced.get() + 1);
            self.bodies.borrow_mut().insert(id.into(), body.into());
            Ok(())
        }
        fn metadata_now(
            &self,
            _: &str,
        ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
            Ok(self.metadata.borrow().clone())
        }
        fn has_body(&self, id: &str, body: &str) -> Result<bool, String> {
            Ok(self.bodies.borrow().get(id).is_some_and(|b| b == body))
        }
        fn supersede(&self, dep: &str, _: &str) -> Result<(), String> {
            // A superseded item is terminal, so it has no hold left to lift.
            self.held.borrow_mut().remove(dep);
            self.superseded.borrow_mut().push(dep.into());
            Ok(())
        }
        fn record(&self, request: &str, key_value: &str) -> Result<(), String> {
            if key_value.ends_with('=') && self.record_fails.replace(false) {
                return Err("the store is away".into());
            }
            let (k, v) = key_value.split_once('=').unwrap();
            self.recorded
                .borrow_mut()
                .push(format!("{request} {k}={v}"));
            if request == "sp-r1" || request == "sp-r2" {
                self.metadata.borrow_mut().insert(k.into(), v.into());
            }
            Ok(())
        }
        fn manual_hold(&self, dep: &str) -> Result<Option<Option<String>>, String> {
            Ok(Some(self.reasons.borrow().get(dep).cloned()))
        }
        fn set_manual_hold(&self, dep: &str, why: String) -> Result<(), String> {
            self.held.borrow_mut().insert(dep.into());
            self.reasons.borrow_mut().insert(dep.into(), why);
            Ok(())
        }
        fn release(&self, dep: &str) -> Result<bool, String> {
            if self.release_fails.replace(false) {
                return Err("the store is away".into());
            }
            let ours = self
                .reasons
                .borrow()
                .get(dep)
                .is_none_or(|why| why.starts_with(::bead::source_check::HOLD_WHY));
            Ok(ours && self.held.borrow_mut().remove(dep))
        }
        fn rostered(&self) -> Result<bool, String> {
            Ok(true)
        }
        fn express(&self, dep: &str) -> Result<bool, String> {
            Ok(self.express && !self.not_express.borrow().contains(dep))
        }
        fn pass_waits(&self, request: &str, dep: &str) -> Result<bool, String> {
            Ok(self.passes.borrow().contains(&(request.into(), dep.into())))
        }
        fn pass_over(&self, request: &str, dep: &str, _: &str) -> Result<(), String> {
            self.passes.borrow_mut().push((request.into(), dep.into()));
            Ok(())
        }
    }

    const DRAFT: &str = "### Draft: Fix it\n\nthe new body\n";

    fn reviewing(
        request: &str,
        notes: &str,
        world: &Held,
        followups: &[(&str, &str)],
    ) -> super::Review {
        super::Review {
            request: request.into(),
            notes: of(notes),
            metadata: world.metadata.borrow().clone(),
            filed: Some(("builder".into(), "sp-b".into())),
            followup_of: None,
            dependents: followups
                .iter()
                .map(|(d, t)| (d.to_string(), t.to_string()))
                .collect(),
            origin: None,
        }
    }

    fn matching(world: &Held, notes: &str, call: ::bead::source_check::Call) {
        let record = ::bead::source_check::Record {
            call,
            judged: ::bead::source_check::judgeable(&of(notes), &world.metadata.borrow()),
            ledger: serde_json::json!({}),
        };
        world
            .metadata
            .borrow_mut()
            .insert(record.key(), record.encode().into());
    }

    const FOLLOWUP: [(&str, &str); 1] = [("sp-f1", "Fix it")];

    #[test_id(tlstzgr)]
    #[test]
    fn with_source_check_rostered_a_review_leaves_the_body_until_a_match_replaces_it_and_releases_the_follow_up(
    ) {
        let world = Held::default();
        assert_eq!(
            reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_done(true, &world),
            None
        );
        assert!(
            world.bodies.borrow().is_empty(),
            "the body is replaced at done"
        );
        assert!(world.held.borrow().contains("sp-f1"));
        assert_eq!(
            ::bead::held(&of(DRAFT), &world.metadata.borrow()),
            [("Fix it".to_string(), "sp-f1".to_string())]
        );
        let unmatched = reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_allowed(&world);
        assert_eq!(unmatched, Ok(vec![]), "nothing is allowed before a verdict");
        assert!(world.bodies.borrow().is_empty());
        matching(&world, DRAFT, ::bead::source_check::Call::Match);
        assert_eq!(
            reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_allowed(&world),
            Ok(vec!["sp-f1".to_string()])
        );
        assert_eq!(
            world.bodies.borrow()["sp-f1"],
            "Drafted by Skuld: sp-r1\n\nthe new body\n"
        );
        assert!(world.held.borrow().is_empty());
        let before = (
            world.bodies.borrow().clone(),
            world.noted.borrow().clone(),
            world.metadata.borrow().clone(),
        );
        assert_eq!(
            reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_allowed(&world),
            Ok(vec![])
        );
        assert_eq!(
            before,
            (
                world.bodies.borrow().clone(),
                world.noted.borrow().clone(),
                world.metadata.borrow().clone()
            )
        );
    }

    #[test_id(tas835z)]
    #[test]
    fn a_later_review_re_points_the_source_check_hold_to_its_own_request() {
        let world = Held::default();
        reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_done(true, &world);
        assert_eq!(
            ::bead::source_check::held_for(&world.reasons.borrow()["sp-f1"]),
            Some("sp-r1")
        );
        assert_eq!(
            reviewing("sp-r2", DRAFT, &world, &FOLLOWUP).on_done(true, &world),
            None
        );
        assert_eq!(
            world.reasons.borrow()["sp-f1"],
            ::bead::source_check::hold_why("sp-r2")
        );
    }

    #[test_id(tzqwjrk)]
    #[test]
    fn a_review_leaves_a_manual_hold_of_another_reason_as_it_is() {
        let world = Held::default();
        let parked = "parked by hand".to_string();
        world
            .reasons
            .borrow_mut()
            .insert("sp-f1".into(), parked.clone());
        assert_eq!(
            reviewing("sp-r2", DRAFT, &world, &FOLLOWUP).on_done(true, &world),
            None
        );
        assert_eq!(world.reasons.borrow()["sp-f1"], parked);
    }

    #[test_id(t25ik8x)]
    #[test]
    fn the_verb_declines_a_declined_draft_again_under_its_standing_reason() {
        let mut metadata = serde_json::Map::new();
        let key = ::bead::draft_key(::bead::DraftMark::Declined, "T");
        metadata.insert(key, "as first said".into());
        let mut ran = Vec::new();
        let (code, said) = super::decline_as_standing(&metadata, "sp-r1", "T", "other", |argv| {
            ran = argv.to_vec();
            (1, "not released".into())
        });
        assert_eq!(code, super::CANNOT_TELL, "{said}");
        assert_eq!(ran.last().map(String::as_str), Some("as first said"));
    }

    #[test_id(tn1ksl8)]
    #[test]
    fn an_application_cut_short_at_the_release_is_finished_by_applying_again() {
        let world = Held::default();
        reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_done(true, &world);
        matching(&world, DRAFT, ::bead::source_check::Call::Match);
        world.release_fails.set(true);
        let (code, said) = reviewing("sp-r1", DRAFT, &world, &FOLLOWUP)
            .on_allowed(&world)
            .unwrap_err();
        assert_eq!(code, super::CANNOT_TELL, "{said}");
        assert!(world.held.borrow().contains("sp-f1"));
        assert_eq!(
            ::bead::held(&of(DRAFT), &world.metadata.borrow()).len(),
            1,
            "the mark stands until the release"
        );
        assert_eq!(
            reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_allowed(&world),
            Ok(vec!["sp-f1".to_string()])
        );
        assert!(world.held.borrow().is_empty());
    }

    #[test_id(t5r2qwc)]
    #[test]
    fn a_redraft_that_applies_clears_what_its_origin_still_held() {
        let world = Held::default();
        let better = "### Draft: Fix it\n\nthe better body\n";
        reviewing("sp-r2", better, &world, &FOLLOWUP).on_done(true, &world);
        matching(&world, better, ::bead::source_check::Call::Match);
        let mut redraft = reviewing("sp-r2", better, &world, &FOLLOWUP);
        let key = ::bead::draft_key(::bead::DraftMark::Held, "Fix it");
        redraft.origin = Some(("sp-r0".into(), vec![(key.clone(), "sp-f1".into())]));
        assert_eq!(redraft.on_allowed(&world), Ok(vec!["sp-f1".to_string()]));
        assert!(
            world.recorded.borrow().contains(&format!("sp-r0 {key}=")),
            "{:?}",
            world.recorded.borrow()
        );
    }

    /// The stored rows a redraft `sp-r2` of `sp-r0` is reviewed from. The origin holds "T" for
    /// `sp-f1`, and its notes have no writer record.
    struct Redraft {
        origin: serde_json::Map<String, serde_json::Value>,
    }

    const REDRAFT: &str = "### Draft: T\n\nthe better body\n";

    impl Redraft {
        fn holding(marks: &[(::bead::DraftMark, &str)]) -> Self {
            let origin = marks
                .iter()
                .map(|(mark, v)| (::bead::draft_key(*mark, "T"), (*v).into()))
                .collect();
            Redraft { origin }
        }
    }

    impl super::Reading for Redraft {
        fn description(&self, id: &str) -> Result<String, String> {
            Ok(match id {
                "sp-r2" => ::bead::source_check::redraft_line("sp-r0"),
                _ => String::new(),
            })
        }
        fn metadata(&self, id: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
            Ok(match id {
                "sp-r0" => self.origin.clone(),
                _ => drafts::notes::Notebook::session(&[REDRAFT]).metadata,
            })
        }
        fn notes(&self, id: &str) -> Result<String, String> {
            Ok(match id {
                "sp-r0" => "x".into(),
                _ => drafts::notes::Notebook::session(&[REDRAFT]).notes,
            })
        }
        fn blocked_dependents(&self, _: &str) -> Result<Vec<crate::bd::Dependent>, String> {
            Ok(vec![crate::bd::Dependent {
                id: "sp-f1".into(),
                title: "T".into(),
                open: true,
            }])
        }
    }

    /// What `sp-r2`'s review and apply record on its origin.
    fn recorded_on_origin(store: &Redraft) -> Vec<String> {
        let world = Held::default();
        let review = || {
            let mut review = super::review_of("sp-r2", store).unwrap_or_else(|e| panic!("{e}"));
            review.metadata = world.metadata.borrow().clone();
            review
        };
        assert_eq!(review().on_done(true, &world), None);
        matching(&world, REDRAFT, ::bead::source_check::Call::Match);
        assert_eq!(review().on_allowed(&world), Ok(vec!["sp-f1".to_string()]));
        let recorded = world.recorded.borrow();
        recorded
            .iter()
            .filter(|r| r.starts_with("sp-r0 "))
            .cloned()
            .collect()
    }

    #[test_id(tn18ano)]
    #[test]
    fn a_redraft_clears_its_origins_held_mark_when_the_origins_notes_have_no_writer_record() {
        let store = Redraft::holding(&[(::bead::DraftMark::Held, "sp-f1")]);
        let key = ::bead::draft_key(::bead::DraftMark::Held, "T");
        assert_eq!(recorded_on_origin(&store), [format!("sp-r0 {key}=")]);
    }

    #[test_id(tpm0x0b)]
    #[test]
    fn a_redraft_leaves_a_held_mark_its_origin_declined() {
        let store = Redraft::holding(&[
            (::bead::DraftMark::Held, "sp-f1"),
            (::bead::DraftMark::Declined, "no"),
        ]);
        assert_eq!(recorded_on_origin(&store), Vec::<String>::new());
    }

    const TWO_REVIEWS: &str = "### Draft: Fix it\n\nthe new body\n\n### Draft: Fix more\n\nmore\n";
    const TWO_FOLLOWUPS: [(&str, &str); 2] = [("sp-f1", "Fix it"), ("sp-f2", "Fix more")];

    fn mark(world: &Held, kind: ::bead::DraftMark, title: &str, value: &str) {
        world
            .metadata
            .borrow_mut()
            .insert(::bead::draft_key(kind, title), value.into());
    }

    fn hold(world: &Held, id: &str, why: String) {
        world.held.borrow_mut().insert(id.into());
        world.reasons.borrow_mut().insert(id.into(), why);
    }

    /// A hand's hold and a later review's, neither of which a settling request lifts.
    fn hold_bystanders(world: &Held) {
        hold(world, "sp-parked", "parked by hand".into());
        hold(world, "sp-later", ::bead::source_check::hold_why("sp-r9"));
    }

    fn held_now(world: &Held) -> Vec<String> {
        world.held.borrow().iter().cloned().collect()
    }

    fn declined_note(world: &Held, id: &str) -> Vec<String> {
        world
            .noted
            .borrow()
            .iter()
            .filter(|(on, text)| on == id && text.contains("declined"))
            .map(|(_, text)| text.clone())
            .collect()
    }

    /// Two reviews held by `sp-r1`, "Fix more" declined and the rest matched.
    fn one_declined_and_the_other_matched(world: &Held) {
        reviewing("sp-r1", TWO_REVIEWS, world, &TWO_FOLLOWUPS).on_done(true, world);
        mark(world, ::bead::DraftMark::Declined, "Fix more", "dup");
        let held = held_now(world);
        assert!(
            held.contains(&"sp-f1".into()) && held.contains(&"sp-f2".into()),
            "one title is outstanding: {held:?}"
        );
        matching(world, TWO_REVIEWS, ::bead::source_check::Call::Match);
    }

    #[test_id(tl2tbjn)]
    #[test]
    fn applying_the_last_review_releases_the_follow_up_whose_review_was_declined() {
        let world = Held::default();
        hold_bystanders(&world);
        one_declined_and_the_other_matched(&world);
        let applied = reviewing("sp-r1", TWO_REVIEWS, &world, &TWO_FOLLOWUPS).on_allowed(&world);
        assert_eq!(applied, Ok(vec!["sp-f1".to_string(), "sp-f2".to_string()]));
        assert_eq!(held_now(&world), ["sp-later", "sp-parked"]);
        assert!(!world.bodies.borrow().contains_key("sp-f2"));
        assert_eq!(
            declined_note(&world, "sp-f2"),
            ["This item's review in the Skuld request sp-r1 was declined: it stands as filed."]
        );
        assert!(declined_note(&world, "sp-f1").is_empty());
    }

    #[test_id(t2vpine)]
    #[test]
    fn a_release_cut_short_after_applying_is_named_and_finished_by_applying_again() {
        let world = Held::default();
        one_declined_and_the_other_matched(&world);
        world.unhold_fails.set(true);
        let review = || reviewing("sp-r1", TWO_REVIEWS, &world, &TWO_FOLLOWUPS);
        let (code, said) = review().on_allowed(&world).unwrap_err();
        assert_eq!(code, super::CANNOT_TELL, "{said}");
        assert!(
            said.contains("sp-f2: the store is away")
                && said.contains("spira-lc skuld-apply sp-r1"),
            "{said}"
        );
        assert_eq!(review().on_allowed(&world), Ok(vec!["sp-f2".to_string()]));
        assert!(held_now(&world).is_empty());
        assert_eq!(declined_note(&world, "sp-f2").len(), 1);
        assert_eq!(world.replaced.get(), 1);
    }

    #[test_id(t7w2h1m)]
    #[test]
    fn applying_a_redraft_releases_the_follow_up_only_its_origin_reviewed() {
        let world = Held::default();
        for id in ["sp-f1", "sp-f2"] {
            hold(&world, id, ::bead::source_check::hold_why("sp-r2"));
        }
        let review = || reviewing("sp-r2", DRAFT, &world, &FOLLOWUP);
        assert_eq!(review().on_done(true, &world), None);
        matching(&world, DRAFT, ::bead::source_check::Call::Match);
        let applied = review().on_allowed(&world);
        assert_eq!(applied, Ok(vec!["sp-f1".to_string(), "sp-f2".to_string()]));
        assert!(held_now(&world).is_empty());
        assert_eq!(declined_note(&world, "sp-f2").len(), 1);
    }

    #[test_id(txa00m6)]
    #[test]
    fn a_review_whose_step_is_recorded_is_applied_and_read_beside_one_still_awaiting_its_match() {
        const NOTES: &str = "### Draft: Fix it\n\nthe new body\nBefore filing: write sop-x; by the Concierge\n\n### Draft: Fix more\n\nmore\n";
        let world = Held {
            express: true,
            ..Held::default()
        };
        for (id, title) in TWO_FOLLOWUPS {
            hold(&world, id, ::bead::source_check::hold_why("sp-r1"));
            mark(&world, ::bead::DraftMark::Held, title, id);
        }
        let line = "Before filing: write sop-x; by the Concierge".to_string();
        let done = drafts::owed::record(&[line], "concierge", "wrote it");
        mark(&world, ::bead::DraftMark::Owed, "Fix it", &done);
        // The second follow-up is not express, so it still awaits its match.
        world.not_express.borrow_mut().insert("sp-f2".into());

        let applied = reviewing("sp-r1", NOTES, &world, &TWO_FOLLOWUPS).on_allowed(&world);
        assert_eq!(applied, Ok(vec!["sp-f1".to_string()]));
        assert!(!world.bodies.borrow().contains_key("sp-f2"));
        assert_eq!(held_now(&world), ["sp-f2"]);
        assert_eq!(
            *world.passes.borrow(),
            [("sp-r1".to_string(), "sp-f1".to_string())]
        );
    }

    /// A redraft whose notes draft `sp-f1` only, both follow-ups' holds naming it.
    fn moved_to_a_redraft(express: bool) -> Held {
        let world = Held {
            express,
            ..Held::default()
        };
        for id in ["sp-f1", "sp-f2"] {
            hold(&world, id, ::bead::source_check::hold_why("sp-r2"));
        }
        hold_bystanders(&world);
        world
    }

    #[test_id(tendoxn)]
    #[test]
    fn work_done_that_applies_at_once_releases_every_follow_up_the_request_holds() {
        for (rostered, express) in [(true, true), (false, false)] {
            let world = moved_to_a_redraft(express);
            let done = reviewing("sp-r2", DRAFT, &world, &FOLLOWUP).on_done(rostered, &world);
            assert_eq!(done, None, "rostered {rostered}");
            assert_eq!(held_now(&world), ["sp-later", "sp-parked"]);
            assert_eq!(
                world.bodies.borrow()["sp-f1"],
                "Drafted by Skuld: sp-r2\n\nthe new body\n"
            );
            assert!(declined_note(&world, "sp-f1").is_empty());
            assert!(!world.bodies.borrow().contains_key("sp-f2"));
            assert_eq!(declined_note(&world, "sp-f2").len(), 1);
        }
    }

    #[test_id(tollfve)]
    #[test]
    fn a_release_cut_short_at_done_leaves_the_request_working_until_done_again() {
        let world = moved_to_a_redraft(true);
        world.unhold_fails.set(true);
        let review = || reviewing("sp-r2", DRAFT, &world, &FOLLOWUP);
        let (code, said) = review().on_done(true, &world).expect("not done");
        assert_eq!(code, super::CANNOT_TELL, "{said}");
        assert!(
            said.contains("left WORKING") && said.contains("sp-f1: the store is away"),
            "{said}"
        );
        assert_eq!(review().on_done(true, &world), None);
        assert_eq!(held_now(&world), ["sp-later", "sp-parked"]);
        assert_eq!(world.replaced.get(), 1, "the body is applied once");
        assert_eq!(declined_note(&world, "sp-f2").len(), 1);
    }

    #[test_id(tlhxgoo)]
    #[test]
    fn applying_a_redraft_that_is_not_done_releases_none_of_the_holds_moved_to_it() {
        let world = Held {
            working: true,
            ..Held::default()
        };
        hold(&world, "sp-f2", ::bead::source_check::hold_why("sp-r2"));
        let applied = reviewing("sp-r2", "", &world, &[]).on_allowed(&world);
        assert_eq!(applied, Ok(vec![]));
        assert_eq!(held_now(&world), ["sp-f2"]);
        assert!(declined_note(&world, "sp-f2").is_empty());
    }

    #[test_id(thwgqim)]
    #[test]
    fn apply_finishes_the_release_a_done_that_left_the_request_working_owes() {
        let world = Held {
            working: true,
            ..moved_to_a_redraft(true)
        };
        world.unhold_fails.set(true);
        let review = || reviewing("sp-r2", DRAFT, &world, &FOLLOWUP);
        assert!(review().on_done(true, &world).is_some());
        let applied = review().on_allowed(&world);
        assert_eq!(applied, Ok(vec!["sp-f1".to_string(), "sp-f2".to_string()]));
    }

    #[test_id(tmsw5sy)]
    #[test]
    fn work_done_with_a_review_still_held_releases_no_declined_follow_up() {
        let world = moved_to_a_redraft(false);
        let done = reviewing("sp-r2", DRAFT, &world, &FOLLOWUP).on_done(true, &world);
        assert_eq!(done, None);
        assert_eq!(
            held_now(&world),
            ["sp-f1", "sp-f2", "sp-later", "sp-parked"]
        );
        assert!(declined_note(&world, "sp-f2").is_empty());
    }

    /// `sp-r1` holds a review of `sp-f1`, declined, and `title` is what Spira filed or applied.
    fn declined_beside(world: &Held, title: &str, filed_as: &str) {
        hold(world, "sp-f1", ::bead::source_check::hold_why("sp-r1"));
        hold_bystanders(world);
        mark(world, ::bead::DraftMark::Held, "Fix it", "sp-f1");
        mark(world, ::bead::DraftMark::Declined, "Fix it", "dup");
        mark(world, ::bead::DraftMark::Filed, title, filed_as);
    }

    fn filed_answer(world: &Held, notes: &str, id: &str) -> (i32, String) {
        let answer = super::answer(drafts::Filing::Done(id.to_string()));
        super::released_after("sp-r1", answer, || Ok(of(notes)), world)
    }

    const NEW_ITEM: &str = "### Draft: Fix it\n\nbody\n\n### Draft: New\n\nnew\n";
    const REPLACEMENT: &str = "### Draft: Fix it\n\nbody\n\n### Replace sp-item: New\n\nnew\n";

    #[test_id(t4a09u9)]
    #[test]
    fn spiras_filing_or_replacement_of_the_last_title_releases_a_declined_review() {
        for (notes, id) in [(NEW_ITEM, "sp-new"), (REPLACEMENT, "sp-item")] {
            let world = Held::default();
            declined_beside(&world, "New", id);
            let (code, said) = filed_answer(&world, notes, id);
            assert_eq!(code, 0, "{said}");
            assert_eq!(
                drafts::Filing::decode(&said),
                Some(drafts::Filing::Done(id.into()))
            );
            assert_eq!(held_now(&world), ["sp-later", "sp-parked"]);
            assert_eq!(declined_note(&world, "sp-f1").len(), 1);
        }
    }

    #[test_id(tu9b7ah)]
    #[test]
    fn a_release_cut_short_after_spiras_filing_is_named_and_finished_by_the_retry() {
        let world = Held::default();
        declined_beside(&world, "New", "sp-new");
        world.unhold_fails.set(true);
        let (code, said) = filed_answer(&world, NEW_ITEM, "sp-new");
        assert_eq!(code, super::CANNOT_TELL, "{said}");
        assert!(
            said.contains("sp-f1") && said.contains("skuld-apply sp-r1"),
            "{said}"
        );
        assert_eq!(filed_answer(&world, NEW_ITEM, "sp-new").0, 0);
        assert_eq!(held_now(&world), ["sp-later", "sp-parked"]);
        assert_eq!(declined_note(&world, "sp-f1").len(), 1);
    }

    #[test_id(tkeeakc)]
    #[test]
    fn a_filing_that_leaves_a_title_outstanding_releases_nothing() {
        let world = Held::default();
        declined_beside(&world, "New", "sp-new");
        let notes = format!("{NEW_ITEM}\n### Draft: Later\n\nlater\n");
        assert_eq!(filed_answer(&world, &notes, "sp-new").0, 0);
        assert_eq!(held_now(&world), ["sp-f1", "sp-later", "sp-parked"]);
    }

    #[test_id(tm0y6ym)]
    #[test]
    fn applying_a_settled_request_finishes_the_release_a_filing_by_hand_left() {
        let world = Held::default();
        declined_beside(&world, "New", "sp-new");
        let applied = reviewing("sp-r1", NEW_ITEM, &world, &FOLLOWUP).on_allowed(&world);
        assert_eq!(applied, Ok(vec!["sp-f1".to_string()]));
        assert_eq!(held_now(&world), ["sp-later", "sp-parked"]);
    }

    #[test_id(tnwvq6c)]
    #[test]
    fn gaps_applies_nothing_and_the_redrafts_match_replaces_the_body_it_waits_for() {
        let world = Held::default();
        reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_done(true, &world);
        matching(&world, DRAFT, ::bead::source_check::Call::Gaps(1));
        assert_eq!(
            reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_allowed(&world),
            Ok(vec![])
        );
        assert!(world.bodies.borrow().is_empty());
        assert!(world.held.borrow().contains("sp-f1"));
        let redraft = Held {
            metadata: Default::default(),
            ..Held::default()
        };
        let better = "### Draft: Fix it\n\nthe better body\n";
        reviewing("sp-r2", better, &redraft, &FOLLOWUP).on_done(true, &redraft);
        matching(&redraft, better, ::bead::source_check::Call::Match);
        assert_eq!(
            reviewing("sp-r2", better, &redraft, &FOLLOWUP).on_allowed(&redraft),
            Ok(vec!["sp-f1".to_string()])
        );
        assert_eq!(
            redraft.bodies.borrow()["sp-f1"],
            "Drafted by Skuld: sp-r2\n\nthe better body\n"
        );
    }

    #[test_id(tcdnpz9)]
    #[test]
    fn an_amendment_held_for_the_source_check_is_noted_on_its_item_only_after_the_match() {
        let world = Held::default();
        assert_eq!(
            reviewing("sp-r1", AMEND, &world, &[]).on_done(true, &world),
            None
        );
        assert!(world.noted.borrow().is_empty());
        matching(&world, AMEND, ::bead::source_check::Call::Match);
        assert_eq!(
            reviewing("sp-r1", AMEND, &world, &[]).on_allowed(&world),
            Ok(vec![]),
            "no hold was placed, so none was lifted"
        );
        assert_eq!(
            *world.noted.borrow(),
            [(
                "sp-x".to_string(),
                "Amended by Skuld: sp-r1\n\nnew evidence".to_string()
            )]
        );
        assert_eq!(
            reviewing("sp-r1", AMEND, &world, &[]).on_allowed(&world),
            Ok(vec![])
        );
        assert_eq!(world.noted.borrow().len(), 1);
    }

    /// The stored rows of an amendment-only request: no `Review` or `Redraft of:` line, nothing
    /// waiting on it, and one amendment of an item an earlier request's hold is on.
    struct AmendmentOnlyRow {
        metadata: serde_json::Map<String, serde_json::Value>,
    }

    const STORED_AMEND: &str = "### Amend sp-damzh3.2: Drop the two retired Ops keys from the test fixture, now that the Ops removal has landed\n\nEvidence, Concierge (request sp-1rgyy1):\n\n- the fixture still sets both keys\n";

    impl super::Reading for AmendmentOnlyRow {
        fn description(&self, _: &str) -> Result<String, String> {
            Ok("Source: words\n\n## Intent\nConcierge: drop the two retired Ops keys.\n\n## Outcome wanted\nThe fixture no longer sets them.\n".into())
        }
        fn metadata(&self, _: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
            let mut all = drafts::notes::Notebook::session(&[STORED_AMEND]).metadata;
            all.extend(self.metadata.clone());
            Ok(all)
        }
        fn notes(&self, _: &str) -> Result<String, String> {
            Ok(drafts::notes::Notebook::session(&[STORED_AMEND]).notes)
        }
        fn blocked_dependents(&self, _: &str) -> Result<Vec<crate::bd::Dependent>, String> {
            Ok(Vec::new())
        }
    }

    #[test_id(t5k3z5a)]
    #[test]
    fn a_matched_amendment_only_request_notes_its_item_and_lifts_the_earlier_reviews_hold() {
        let world = Held::default();
        world.held.borrow_mut().insert("sp-damzh3.2".into());
        let review = || {
            let store = AmendmentOnlyRow {
                metadata: world.metadata.borrow().clone(),
            };
            super::review_of("sp-r1", &store).unwrap_or_else(|e| panic!("{e}"))
        };
        assert_eq!(review().on_done(true, &world), None);
        assert!(world.noted.borrow().is_empty());
        matching(&world, STORED_AMEND, ::bead::source_check::Call::Match);
        let released = review().on_allowed(&world);
        assert_eq!(world.noted.borrow().len(), 1);
        assert!(
            world.held.borrow().is_empty(),
            "the hold stands: {released:?}"
        );
        assert_eq!(released, Ok(vec!["sp-damzh3.2".to_string()]));
    }

    const SELF_AMEND: &str = "### Amend sp-f1: Fix it\n\nnew evidence\n";

    fn noted_once_on_the_follow_up(world: &Held) {
        assert_eq!(
            *world.noted.borrow(),
            [(
                "sp-f1".to_string(),
                "Amended by Skuld: sp-r1\n\nnew evidence".to_string()
            )]
        );
        assert!(world.superseded.borrow().is_empty());
        assert!(world.held.borrow().is_empty());
    }

    #[test_id(tg3jbc2)]
    #[test]
    fn a_follow_up_amended_by_its_own_review_takes_the_evidence_on_the_match_and_is_released() {
        let world = Held::default();
        let review = || reviewing("sp-r1", SELF_AMEND, &world, &FOLLOWUP);
        assert_eq!(review().on_done(true, &world), None);
        assert!(world.noted.borrow().is_empty());
        assert!(world.held.borrow().contains("sp-f1"));
        matching(&world, SELF_AMEND, ::bead::source_check::Call::Match);
        assert_eq!(review().on_allowed(&world), Ok(vec!["sp-f1".to_string()]));
        noted_once_on_the_follow_up(&world);
    }

    #[test_id(tf1vl6i)]
    #[test]
    fn a_follow_up_amending_itself_is_noted_and_released_at_done_where_no_source_check_runs() {
        let world = Held::default();
        world.held.borrow_mut().insert("sp-f1".into());
        let review = reviewing("sp-r1", SELF_AMEND, &world, &FOLLOWUP);
        assert_eq!(review.on_done(false, &world), None);
        noted_once_on_the_follow_up(&world);
    }

    #[test_id(tc9yh63)]
    #[test]
    fn a_follow_up_that_is_no_longer_waiting_cannot_amend_itself() {
        let world = Held::default();
        world.claimed.borrow_mut().insert("sp-f1".into());
        let (code, said) = reviewing("sp-r1", SELF_AMEND, &world, &FOLLOWUP)
            .on_done(true, &world)
            .expect("refused");
        assert_eq!(code, super::REFUSED, "{said}");
        assert!(said.contains("sp-f1 is WORKING"), "{said}");
    }

    #[test_id(t1op00i)]
    #[test]
    fn a_follow_up_cannot_fold_into_another_that_is_itself_being_folded() {
        let world = Held::default();
        let notes = "### Amend sp-x: Fix it\n\none\n\n### Amend sp-f1: Fix more\n\ntwo\n";
        let followups = [("sp-f1", "Fix it"), ("sp-f2", "Fix more")];
        let (code, said) = reviewing("sp-r1", notes, &world, &followups)
            .on_done(true, &world)
            .expect("refused");
        assert_eq!(code, super::REFUSED);
        assert!(said.contains("sp-f1 is itself being folded"), "{said}");
    }

    const TWO_AMENDS: &str =
        "### Amend sp-x: Fix x\n\nnew evidence\n\n### Amend sp-y: Fix y\n\nmore evidence\n";

    #[test_id(tmss7go)]
    #[test]
    fn the_release_list_names_only_the_holds_the_match_lifted() {
        let world = Held {
            other_held: ["sp-y".to_string()].into(),
            ..Held::default()
        };
        world.held.borrow_mut().insert("sp-x".into());
        let review = || reviewing("sp-r1", TWO_AMENDS, &world, &[]);
        assert_eq!(review().on_done(true, &world), None);
        matching(&world, TWO_AMENDS, ::bead::source_check::Call::Match);
        assert_eq!(review().on_allowed(&world), Ok(vec!["sp-x".to_string()]));
        assert_eq!(world.noted.borrow().len(), 2);
        assert!(world.held.borrow().is_empty());
        assert!(world.other_held.contains("sp-y"));
    }

    #[test_id(ta5hiku)]
    #[test]
    fn a_fold_into_an_item_held_by_an_earlier_review_releases_that_item() {
        let world = Held::default();
        world.held.borrow_mut().insert("sp-x".into());
        let notes = "### Amend sp-x: Fix it\n\nnew evidence\n";
        let review = || reviewing("sp-r1", notes, &world, &FOLLOWUP);
        assert_eq!(review().on_done(true, &world), None);
        matching(&world, notes, ::bead::source_check::Call::Match);
        assert_eq!(review().on_allowed(&world), Ok(vec!["sp-x".to_string()]));
        assert_eq!(*world.superseded.borrow(), ["sp-f1"]);
        assert!(world.held.borrow().is_empty());
    }

    #[test_id(ty8wxpi)]
    #[test]
    fn an_amendment_whose_mark_could_not_be_cleared_is_finished_though_its_item_was_since_claimed()
    {
        let world = Held::default();
        world.held.borrow_mut().insert("sp-x".into());
        let review = || reviewing("sp-r1", AMEND, &world, &[]);
        assert_eq!(review().on_done(true, &world), None);
        matching(&world, AMEND, ::bead::source_check::Call::Match);
        world.record_fails.set(true);
        assert_eq!(
            review().on_allowed(&world).unwrap_err().0,
            super::CANNOT_TELL
        );
        world.claimed.borrow_mut().insert("sp-x".into());
        assert_eq!(review().on_allowed(&world), Ok(vec![]));
        assert_eq!(world.noted.borrow().len(), 1);
        assert!(::bead::held(&of(AMEND), &world.metadata.borrow()).is_empty());
    }

    #[test_id(tq9u5ro)]
    #[test]
    fn a_fold_from_an_ended_follow_up_is_finished_though_its_survivor_was_since_claimed() {
        let world = Held {
            dropped: ["sp-f1".to_string()].into(),
            ..Held::default()
        };
        world.held.borrow_mut().insert("sp-x".into());
        let notes = "### Amend sp-x: Fix it\n\nnew evidence\n";
        let review = || reviewing("sp-r1", notes, &world, &FOLLOWUP);
        assert_eq!(review().on_done(true, &world), None);
        matching(&world, notes, ::bead::source_check::Call::Match);
        world.record_fails.set(true);
        assert_eq!(
            review().on_allowed(&world).unwrap_err().0,
            super::CANNOT_TELL
        );
        world.claimed.borrow_mut().insert("sp-x".into());
        assert_eq!(review().on_allowed(&world), Ok(vec![]));
        assert_eq!(world.noted.borrow().len(), 2, "the item and the filer");
        assert!(::bead::held(&of(notes), &world.metadata.borrow()).is_empty());
    }

    const UNDEPENDING: &str = "### Draft: Fix it\n\nthe new body\n\nDepends: none\n";

    /// The stored rows the review `sp-r1` of the follow-up `sp-f1`, filed from `sp-b`, is read
    /// from: a split piece's where `verb` is `split`.
    struct FollowupReview {
        verb: &'static str,
        metadata: serde_json::Map<String, serde_json::Value>,
    }

    impl super::Reading for FollowupReview {
        fn description(&self, _: &str) -> Result<String, String> {
            Ok(::bead::review_request_body(
                self.verb,
                "sp-f1",
                "Fix it",
                "spira",
                "builder",
                "sp-b",
                "as filed",
                (None, None),
            ))
        }
        fn metadata(&self, _: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
            let mut all = drafts::notes::Notebook::session(&[UNDEPENDING]).metadata;
            all.extend(self.metadata.clone());
            Ok(all)
        }
        fn notes(&self, _: &str) -> Result<String, String> {
            Ok(drafts::notes::Notebook::session(&[UNDEPENDING]).notes)
        }
        fn blocked_dependents(&self, _: &str) -> Result<Vec<crate::bd::Dependent>, String> {
            Ok(vec![crate::bd::Dependent {
                id: "sp-f1".into(),
                title: "Fix it".into(),
                open: true,
            }])
        }
    }

    fn followup_review(world: &Held, verb: &'static str) -> super::Review {
        let store = FollowupReview {
            verb,
            metadata: world.metadata.borrow().clone(),
        };
        super::review_of("sp-r1", &store).unwrap_or_else(|e| panic!("{e}"))
    }

    fn child_of(state: bead::BeadState, express: bool) -> Held {
        let world = Held {
            express,
            filer_state: Some(state),
            ..Held::default()
        };
        let parent = ("sp-f1".into(), "sp-b".into(), "parent-child".into());
        world.edges.borrow_mut().push(parent);
        world
    }

    fn edges_of(world: &Held) -> Vec<String> {
        let edges = world.edges.borrow();
        edges
            .iter()
            .map(|(id, on, kind)| format!("{id} {kind} {on}"))
            .collect()
    }

    const UNCHANGED: &str = "Drafted by Skuld: sp-r1\n\nthe new body\n\nDepends: none\n";
    const WAITING: &str = "Drafted by Skuld: sp-r1\n\nthe new body\n\nDepends: sp-b\n";

    /// Holds the review's draft, records a match over it and applies it.
    fn apply_held_review(world: &Held, verb: &'static str) {
        assert_eq!(followup_review(world, verb).on_done(true, world), None);
        assert!(world.bodies.borrow().is_empty());
        matching(world, UNDEPENDING, ::bead::source_check::Call::Match);
        assert_eq!(
            followup_review(world, verb).on_allowed(world),
            Ok(vec!["sp-f1".to_string()])
        );
    }

    #[test_id(t7205aq)]
    #[test]
    fn a_held_draft_applies_waiting_on_the_unlanded_bead_the_follow_up_was_filed_from() {
        for state in [bead::BeadState::Working, bead::BeadState::Rework] {
            let world = child_of(state, false);
            apply_held_review(&world, "file-followup");
            assert_eq!(edges_of(&world), ["sp-f1 blocks sp-b"], "{state:?}");
            assert_eq!(
                world.bodies.borrow()["sp-f1"].trim_end(),
                WAITING.trim_end()
            );
        }
    }

    #[test_id(t618khd)]
    #[test]
    fn done_applies_a_follow_ups_draft_waiting_on_the_unlanded_bead_it_was_filed_from() {
        for (rostered, express) in [(true, true), (false, false)] {
            let world = child_of(bead::BeadState::Working, express);
            let review = followup_review(&world, "file-followup");
            assert_eq!(review.on_done(rostered, &world), None);
            assert_eq!(
                edges_of(&world),
                ["sp-f1 blocks sp-b"],
                "rostered {rostered}"
            );
            assert_eq!(
                world.bodies.borrow()["sp-f1"].trim_end(),
                WAITING.trim_end()
            );
        }
    }

    #[test_id(txlh0tx)]
    #[test]
    fn a_draft_applied_twice_leaves_one_edge_and_one_depends_entry() {
        let world = child_of(bead::BeadState::Working, true);
        for _ in 0..2 {
            let review = followup_review(&world, "file-followup");
            assert_eq!(review.on_done(true, &world), None);
        }
        assert_eq!(edges_of(&world), ["sp-f1 blocks sp-b"]);
        assert_eq!(
            world.bodies.borrow()["sp-f1"].trim_end(),
            WAITING.trim_end()
        );
    }

    #[test_id(t1swkj0)]
    #[test]
    fn a_follow_up_of_a_landed_bead_takes_its_draft_as_written_and_gets_no_edge() {
        let world = child_of(bead::BeadState::Landed, false);
        apply_held_review(&world, "file-followup");
        assert_eq!(edges_of(&world), ["sp-f1 parent-child sp-b"]);
        assert_eq!(
            world.bodies.borrow()["sp-f1"].trim_end(),
            UNCHANGED.trim_end()
        );
    }

    #[test_id(tuhtxsv)]
    #[test]
    fn a_follow_up_its_filer_waits_on_gets_no_edge_back_and_neither_does_a_split_piece() {
        for (verb, filer_waits_on) in [
            ("file-followup", vec!["sp-f1".to_string()]),
            ("split", Vec::new()),
        ] {
            let world = Held {
                express: true,
                filer_state: Some(bead::BeadState::Working),
                filer_waits_on,
                ..Held::default()
            };
            let review = followup_review(&world, verb);
            assert_eq!(review.on_done(true, &world), None);
            assert!(edges_of(&world).is_empty(), "{verb}");
            assert_eq!(
                world.bodies.borrow()["sp-f1"].trim_end(),
                UNCHANGED.trim_end()
            );
        }
    }

    #[test_id(tb5v381)]
    #[test]
    fn the_wait_is_named_beside_what_the_drafts_own_depends_line_names_and_added_where_it_has_none()
    {
        for (draft, line) in [
            (
                "### Draft: Fix it\n\nbody\n\nDepends: sp-a\n",
                "body\n\nDepends: sp-a, sp-b",
            ),
            ("### Draft: Fix it\n\nbody\n", "body\n\nDepends: sp-b"),
        ] {
            let world = child_of(bead::BeadState::Working, true);
            for _ in 0..2 {
                let mut review = followup_review(&world, "file-followup");
                review.notes = of(draft);
                assert_eq!(review.on_done(true, &world), None);
            }
            assert_eq!(
                world.bodies.borrow()["sp-f1"].trim_end(),
                format!("Drafted by Skuld: sp-r1\n\n{line}")
            );
        }
    }

    /// The source-check pass `sp-pass` over the review `sp-r1`, applying a match into `world`.
    struct PassOverReview<'a> {
        world: &'a Held,
    }

    impl crate::source_check::World for PassOverReview<'_> {
        fn row(&self, id: &str) -> Result<crate::source_check::Row, String> {
            let store = FollowupReview {
                verb: "file-followup",
                metadata: self.world.metadata.borrow().clone(),
            };
            let mut row = crate::source_check::Row {
                title: "Fix it".into(),
                description: String::new(),
                notes: String::new(),
                external_ref: String::new(),
                metadata: Default::default(),
            };
            if id == "sp-r1" {
                row.description = super::Reading::description(&store, id)?;
                row.notes = super::Reading::notes(&store, id)?;
                row.metadata = super::Reading::metadata(&store, id)?;
            } else if id == "sp-pass" {
                row.description = ::bead::source_check::Pass {
                    request: "sp-r1".into(),
                    repo: "spira".into(),
                    ready: 0,
                    drafts: "ff".into(),
                }
                .body();
            }
            Ok(row)
        }
        fn design(&self, _: &str) -> Result<Option<String>, String> {
            Ok(None)
        }
        fn landing_ref(&self, _: &str) -> Result<String, String> {
            Ok("local/main".into())
        }
        fn path_exists(&self, _: &str, _: &str) -> bool {
            false
        }
        fn set_metadata(&mut self, _: &str, key: &str, value: &str) -> Result<(), String> {
            self.world
                .metadata
                .borrow_mut()
                .insert(key.into(), value.into());
            Ok(())
        }
        fn now(&self) -> i64 {
            0
        }
        fn count(&mut self, _: &crate::source_check::Counted) {}
        fn waiting(&self, _: &str) -> Result<(Option<bead::BeadState>, Vec<String>), String> {
            Ok((self.world.filer_state, Vec::new()))
        }
        fn apply_held(&mut self, _: &str) -> Result<Vec<String>, (i32, String)> {
            followup_review(self.world, "file-followup").on_allowed(self.world)
        }
    }

    #[test_id(tqu53ji)]
    #[test]
    fn a_match_quoting_the_added_depends_line_applies_the_held_draft() {
        let world = child_of(bead::BeadState::Rework, false);
        assert_eq!(
            followup_review(&world, "file-followup").on_done(true, &world),
            None
        );
        let said = crate::source_check::verdict(
            "sp-pass",
            &["match".to_string()],
            Some("requirement: \"as filed\" | delivered | \"Depends: sp-b\""),
            &mut PassOverReview { world: &world },
        )
        .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(said.contains("applied: released sp-f1"), "{said}");
        assert_eq!(edges_of(&world), ["sp-f1 blocks sp-b"]);
        assert_eq!(
            world.bodies.borrow()["sp-f1"].trim_end(),
            WAITING.trim_end()
        );
    }

    #[test_id(ty5n4xr)]
    #[test]
    fn an_express_follow_ups_body_is_replaced_at_done_with_one_pass_waiting_on_it_only_where_rostered(
    ) {
        for (rostered, passes) in [(true, 1), (false, 0)] {
            let world = Held {
                express: true,
                ..Held::default()
            };
            assert_eq!(
                reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_done(rostered, &world),
                None
            );
            assert_eq!(
                world.bodies.borrow()["sp-f1"],
                "Drafted by Skuld: sp-r1\n\nthe new body\n"
            );
            assert_eq!(world.passes.borrow().len(), passes, "rostered {rostered}");
            assert!(world.held.borrow().is_empty());
        }
    }

    #[test_id(twemyli)]
    #[test]
    fn a_pass_is_owed_until_one_waits_on_the_follow_up() {
        let world = Held {
            express: true,
            ..Held::default()
        };
        let owed = || {
            let review = reviewing("sp-r1", DRAFT, &world, &FOLLOWUP);
            let sorted = review.sort_reviews(true, &world).expect("judged");
            review.passes_owed(&sorted.now, &world).unwrap().len()
        };
        assert_eq!(owed(), 1);
        for _ in 0..2 {
            let review = reviewing("sp-r1", DRAFT, &world, &FOLLOWUP);
            assert_eq!(review.on_done(true, &world), None);
        }
        assert_eq!((owed(), world.passes.borrow().len()), (0, 1));
    }

    #[test_id(tkj3d1m)]
    #[test]
    fn with_source_check_not_rostered_done_applies_the_review_and_the_amendment_as_before() {
        let world = Held::default();
        assert_eq!(
            reviewing("sp-r1", DRAFT, &world, &FOLLOWUP).on_done(false, &world),
            None
        );
        assert_eq!(
            world.bodies.borrow()["sp-f1"],
            "Drafted by Skuld: sp-r1\n\nthe new body\n"
        );
        assert!(world.held.borrow().is_empty() && world.passes.borrow().is_empty());
        assert!(::bead::held(&of(DRAFT), &world.metadata.borrow()).is_empty());
        assert_eq!(
            reviewing("sp-r2", AMEND, &world, &[]).on_done(false, &world),
            None
        );
        assert_eq!(world.noted.borrow().len(), 1);
    }

    fn no_item(id: &str) -> Result<super::Item, String> {
        panic!("a draft reads no item, not {id}")
    }

    fn no_supersede(_: &str, _: &str) -> Result<(), String> {
        panic!("nothing is superseded")
    }

    /// A plane where the follow-up and the request are spira's, and `sp-x` is `state` in `repo`.
    fn plane(
        state: bead::BeadState,
        repo: &'static str,
    ) -> impl Fn(&str) -> Result<super::Item, String> {
        move |id| {
            let (state, repo) = if id == "sp-x" {
                (state, repo)
            } else {
                (bead::BeadState::Ready, "spira")
            };
            Ok(super::Item {
                state: Some(state),
                superseded_by: None,
                repo: Some(repo.to_string()),
                title: format!("title of {id}"),
                waits_on: Vec::new(),
            })
        }
    }

    const AMEND: &str = "### Amend sp-x: Fix x\n\nnew evidence\n";

    type Effect = (&'static str, String, String);

    fn amend_review(
        item: impl Fn(&str) -> Result<super::Item, String>,
        supersede: Result<(), String>,
    ) -> (Option<(i32, String)>, Vec<Effect>) {
        let effects = std::cell::RefCell::new(Vec::new());
        let log = |what, a: &str, b: &str| {
            effects
                .borrow_mut()
                .push((what, a.to_string(), b.to_string()))
        };
        let filed = ("builder".to_string(), "sp-b0".to_string());
        let out = super::apply_reviews(
            "sp-r1",
            Some(&filed),
            &deps(),
            &of(AMEND),
            item,
            |_, _| panic!("an amendment replaces no body"),
            |id, t| {
                log("note", id, t);
                Ok(())
            },
            |dep, survivor| {
                log("supersede", dep, survivor);
                supersede.clone()
            },
            |_, _| panic!("an amendment records no draft"),
        );
        (out, effects.into_inner())
    }

    fn effect(what: &'static str, a: &str, b: &str) -> Effect {
        (what, a.to_string(), b.to_string())
    }

    #[test_id(tfkfl8x)]
    #[test]
    fn done_on_a_review_that_amends_notes_the_survivor_supersedes_the_followup_and_tells_the_filer()
    {
        for state in [bead::BeadState::Ready, bead::BeadState::Rework] {
            let (out, effects) = amend_review(plane(state, "spira"), Ok(()));
            assert_eq!(out, None);
            assert_eq!(
                effects,
                [
                    effect("note", "sp-x", "Amended by Skuld: sp-r1, from sp-f1 filed by builder from sp-b0\n\nnew evidence"),
                    effect("supersede", "sp-f1", "sp-x"),
                    effect("note", "sp-b0", "sp-f1 was folded into sp-x (\"title of sp-x\")"),
                ]
            );
        }
    }

    #[test_id(t0gwg4h)]
    #[test]
    fn an_amendment_of_an_item_that_is_not_waiting_in_that_repo_is_refused_and_changes_nothing() {
        for (state, repo) in [
            (bead::BeadState::Working, "spira"),
            (bead::BeadState::Landed, "spira"),
            (bead::BeadState::Ready, "deck"),
        ] {
            let (out, effects) = amend_review(plane(state, repo), Ok(()));
            let (code, out) = out.unwrap();
            assert_eq!(code, super::REFUSED);
            assert_eq!(out, format!("refused: work done: sp-x is {}, not a waiting item of spira; draft sp-f1 instead or name a waiting item", state.as_str()));
            assert!(effects.is_empty(), "{effects:?}");
        }
    }

    /// A plane after `sp-f1` ended as `state`, by `successor`, with `sp-x` claimed since.
    fn ended(
        state: bead::BeadState,
        successor: Option<&'static str>,
        survivor: bead::BeadState,
    ) -> impl Fn(&str) -> Result<super::Item, String> {
        move |id| {
            let mut item = plane(survivor, "spira")(id)?;
            if id == "sp-f1" {
                item.state = Some(state);
                item.superseded_by = successor.map(str::to_string);
            }
            Ok(item)
        }
    }

    #[test_id(teutlnf)]
    #[test]
    fn a_repeat_after_the_filers_note_failed_tells_the_filer_even_when_the_survivor_has_moved_on() {
        let filed = ("builder".to_string(), "sp-b0".to_string());
        let (code, out) = super::apply_reviews(
            "sp-r1",
            Some(&filed),
            &deps(),
            &of(AMEND),
            plane(bead::BeadState::Ready, "spira"),
            |_, _| panic!("no replace"),
            |id, _| {
                if id == "sp-b0" {
                    Err("no".into())
                } else {
                    Ok(())
                }
            },
            |_, _| Ok(()),
            |_, _| panic!("no record"),
        )
        .unwrap();
        assert_eq!(code, super::CANNOT_TELL);
        assert!(
            out.contains("sp-b0 was not told") && out.contains("run work done again"),
            "{out}"
        );
        let (out, effects) = amend_review(
            ended(
                bead::BeadState::Superseded,
                Some("sp-x"),
                bead::BeadState::Working,
            ),
            Ok(()),
        );
        assert_eq!(out, None);
        assert_eq!(
            effects
                .iter()
                .map(|e| (e.0, e.1.as_str()))
                .collect::<Vec<_>>(),
            [("note", "sp-x"), ("supersede", "sp-f1"), ("note", "sp-b0")]
        );
    }

    #[test_id(thoy7gy)]
    #[test]
    fn a_followup_that_ended_another_way_still_has_its_evidence_moved_and_is_not_retired() {
        for (state, successor) in [
            (bead::BeadState::Dropped, None),
            (bead::BeadState::Superseded, Some("sp-other")),
        ] {
            let (out, effects) =
                amend_review(ended(state, successor, bead::BeadState::Ready), Ok(()));
            assert_eq!(out, None);
            assert_eq!(
                effects
                    .iter()
                    .map(|e| (e.0, e.1.as_str()))
                    .collect::<Vec<_>>(),
                [("note", "sp-x"), ("note", "sp-b0")]
            );
            assert_eq!(
                effects[1].2,
                "sp-x (\"title of sp-x\") took the evidence of sp-f1"
            );
        }
        let (out, effects) = amend_review(
            ended(bead::BeadState::Dropped, None, bead::BeadState::Landed),
            Ok(()),
        );
        assert_eq!(out.unwrap().0, super::REFUSED);
        assert!(effects.is_empty(), "{effects:?}");
    }

    #[test_id(tncpebf)]
    #[test]
    fn an_amendment_of_a_followup_with_an_order_of_its_own_is_refused() {
        let ordered = |id: &str| {
            let mut item = plane(bead::BeadState::Ready, "spira")(id)?;
            if id == "sp-f1" {
                item.waits_on = vec!["sp-r1".into(), "sp-x".into(), "sp-b0".into()];
            }
            Ok(item)
        };
        let (out, effects) = amend_review(ordered, Ok(()));
        let (code, out) = out.unwrap();
        assert_eq!(code, super::REFUSED);
        assert!(
            out.contains("sp-f1 waits on sp-b0,") && out.contains("draft sp-f1 instead"),
            "{out}"
        );
        assert!(effects.is_empty(), "{effects:?}");
    }

    #[test_id(tlkgx8o)]
    #[test]
    fn an_amendment_that_would_move_no_evidence_is_refused_at_done() {
        let (code, out) = super::skuld_draft_notes_refusal(
            "sp-r1",
            &of("### Amend sp-x: Fix x\nno blank line\n"),
        )
        .unwrap();
        assert_eq!(code, super::REFUSED);
        assert!(out.contains("Fix x") && out.contains("work note"), "{out}");
    }

    #[test_id(tydp651)]
    #[test]
    fn a_failed_supersede_leaves_the_request_working_and_says_the_note_was_written() {
        let (out, effects) = amend_review(plane(bead::BeadState::Ready, "spira"), Err("no".into()));
        let (code, out) = out.unwrap();
        assert_eq!(code, super::CANNOT_TELL);
        assert!(
            out.contains("WORKING") && out.contains("the evidence note was written on sp-x"),
            "{out}"
        );
        assert_eq!(
            effects.iter().map(|e| e.0).collect::<Vec<_>>(),
            ["note", "supersede"]
        );
    }

    #[test_id(tocrefe)]
    #[test]
    fn a_request_with_nothing_to_retire_notes_each_amendment_on_its_item() {
        let noted = std::cell::RefCell::new(Vec::new());
        let note = |id: &str, t: &str| {
            noted.borrow_mut().push((id.to_string(), t.to_string()));
            Ok(())
        };
        assert_eq!(
            super::apply_amends(
                "sp-r1",
                &::bead::amend_notes(&of(AMEND)),
                plane(bead::BeadState::Ready, "spira"),
                note
            ),
            None
        );
        assert_eq!(
            *noted.borrow(),
            [(
                "sp-x".to_string(),
                "Amended by Skuld: sp-r1\n\nnew evidence".to_string()
            )]
        );
        assert_eq!(
            super::apply_amends(
                "sp-r1",
                &::bead::amend_notes(&of("### Draft: New\n\nbody\n")),
                no_item,
                |_, _| panic!("a draft files nothing")
            ),
            None
        );
        assert_eq!(super::skuld_draft_notes_refusal("sp-r1", &of(AMEND)), None);
    }

    /// Records every write `work done` and the apply-on-match path make; `sp-x` is `state` and
    /// titled `title`, everything else waits.
    struct Writes {
        state: bead::BeadState,
        title: &'static str,
        made: std::cell::RefCell<Vec<(&'static str, String)>>,
    }

    impl Writes {
        fn new(state: bead::BeadState, title: &'static str) -> Writes {
            Writes {
                state,
                title,
                made: Default::default(),
            }
        }
        fn made(&self, what: &'static str, on: &str) -> Result<(), String> {
            self.made.borrow_mut().push((what, on.to_string()));
            Ok(())
        }
    }

    impl ::bead::settle::Releasing for Writes {
        fn live(&self) -> Result<String, String> {
            Ok("[]".into())
        }
        fn successors(&self, _: &str) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }
        fn noted(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn note(&self, id: &str, _: &str) -> Result<(), String> {
            self.made("note", id)
        }
        fn rehold(&self, id: &str, _: String) -> Result<(), String> {
            self.made("hold", id)
        }
        fn unhold(&self, id: &str) -> Result<(), String> {
            self.made("release", id)
        }
    }

    impl super::Applying for Writes {
        fn ended(&self, _: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn metadata_now(
            &self,
            _: &str,
        ) -> Result<serde_json::Map<String, serde_json::Value>, String> {
            Ok(Default::default())
        }
        fn has_body(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn edges(&self, _: &str) -> Result<Vec<(String, String)>, String> {
            Ok(Vec::new())
        }
        fn unlink(&self, id: &str, _: &str) -> Result<(), String> {
            self.made("unlink", id)
        }
        fn block(&self, id: &str, _: &str) -> Result<(), String> {
            self.made("block", id)
        }
        fn item(&self, id: &str) -> Result<super::Item, String> {
            let state = if id == "sp-x" {
                self.state
            } else {
                bead::BeadState::Ready
            };
            Ok(super::Item {
                state: Some(state),
                superseded_by: None,
                repo: Some("spira".to_string()),
                title: self.title.to_string(),
                waits_on: Vec::new(),
            })
        }
        fn replace(&self, id: &str, _: &str) -> Result<(), String> {
            self.made("replace", id)
        }
        fn supersede(&self, dep: &str, _: &str) -> Result<(), String> {
            self.made("supersede", dep)
        }
        fn record(&self, request: &str, _: &str) -> Result<(), String> {
            self.made("record", request)
        }
        fn manual_hold(&self, _: &str) -> Result<Option<Option<String>>, String> {
            Ok(Some(None))
        }
        fn set_manual_hold(&self, dep: &str, _: String) -> Result<(), String> {
            self.made("hold", dep)
        }
        fn release(&self, dep: &str) -> Result<bool, String> {
            self.made("release", dep).map(|()| true)
        }
        fn rostered(&self) -> Result<bool, String> {
            Ok(true)
        }
        fn express(&self, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn pass_waits(&self, _: &str, _: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn pass_over(&self, request: &str, _: &str, _: &str) -> Result<(), String> {
            self.made("pass", request)
        }
    }

    fn request_review(
        notes: &::bead::Session,
        metadata: serde_json::Map<String, serde_json::Value>,
    ) -> super::Review {
        super::Review {
            request: "sp-r1".into(),
            notes: notes.clone(),
            metadata,
            filed: None,
            followup_of: None,
            dependents: Vec::new(),
            origin: None,
        }
    }

    const REPLACE: &str = "### Replace sp-x: Fix x\n\n## Outcome\nwhole new body\n";

    #[test_id(tphkfdz)]
    #[test]
    fn work_done_notes_nothing_on_the_item_of_a_replacement() {
        for rostered in [true, false] {
            let w = Writes::new(bead::BeadState::Ready, "Fix x");
            let review = request_review(&of(REPLACE), Default::default());
            assert_eq!(review.on_done(rostered, &w), None, "{rostered}");
            assert!(w.made.borrow().is_empty(), "{:?}", w.made.borrow());
        }
    }

    #[test_id(t9wnc0f)]
    #[test]
    fn work_done_refuses_a_replacement_that_cannot_be_applied_and_changes_nothing() {
        let both = format!("### Draft: Fix x\n\n## Build\nnew\n\n{REPLACE}");
        for (notes, state, title, said) in [
            (REPLACE, bead::BeadState::Landed, "Fix x", "sp-x is LANDED"),
            (
                REPLACE,
                bead::BeadState::Working,
                "Fix x",
                "sp-x is WORKING",
            ),
            (
                REPLACE,
                bead::BeadState::Ready,
                "Fix y",
                "is headed \"Fix x\", but sp-x is titled \"Fix y\"",
            ),
            (
                both.as_str(),
                bead::BeadState::Ready,
                "Fix x",
                "a draft and a replacement both titled \"Fix x\"",
            ),
        ] {
            for rostered in [true, false] {
                let w = Writes::new(state, title);
                let (code, out) = request_review(&of(notes), Default::default())
                    .on_done(rostered, &w)
                    .expect("refused");
                assert_eq!(code, super::REFUSED);
                assert!(out.contains(said), "{said}: {out}");
                assert!(w.made.borrow().is_empty(), "{:?}", w.made.borrow());
            }
        }
    }

    #[test_id(tj2p4dr)]
    #[test]
    fn a_draft_and_a_replacement_noted_under_one_title_are_refused_until_one_is_withdrawn() {
        let mut book = drafts::notes::Notebook::session(&["### Draft: Fix x\n\n## Build\nnew"]);
        book.write(drafts::notes::SESSION, REPLACE);
        let w = Writes::new(bead::BeadState::Ready, "Fix x");
        let (code, out) = request_review(&book.read(), Default::default())
            .on_done(true, &w)
            .expect("refused");
        assert_eq!(code, super::REFUSED);
        assert!(out.contains("send its heading alone"), "{out}");
        book.write(drafts::notes::SESSION, "### Draft: Fix x");
        assert_eq!(
            request_review(&book.read(), Default::default()).on_done(true, &w),
            None,
            "{}",
            book.notes
        );
        let malformed =
            super::skuld_draft_notes_refusal("sp-r1", &of("### Replace sp-x Fix x\n\nb\n"))
                .expect("refused");
        assert!(malformed.1.contains("### Replace <id>:"), "{}", malformed.1);
    }

    #[test_id(tkw0fyl)]
    #[test]
    fn a_matched_source_check_applies_the_held_amendment_and_never_the_replacement() {
        let notes = format!("### Amend sp-y: Grow y\n\nevidence\n\n{REPLACE}");
        let notes = of(&notes);
        let mut metadata = serde_json::Map::new();
        let record = ::bead::source_check::Record {
            call: ::bead::source_check::Call::Match,
            judged: ::bead::source_check::judgeable(&notes, &metadata),
            ledger: serde_json::json!({}),
        };
        assert_eq!(record.judged.len(), 2, "the verdict lists the replacement");
        metadata.insert(record.key(), record.encode().into());
        metadata.insert(
            ::bead::draft_key(::bead::DraftMark::Held, "Grow y"),
            "sp-y".into(),
        );
        let w = Writes::new(bead::BeadState::Ready, "Fix x");
        assert_eq!(
            request_review(&notes, metadata).on_allowed(&w),
            Ok(vec!["sp-y".to_string()])
        );
        let made = w.made.borrow();
        assert!(made.contains(&("note", "sp-y".to_string())), "{made:?}");
        assert!(!made.iter().any(|(_, on)| on == "sp-x"), "{made:?}");
    }

    #[test_id(ta56fwl)]
    #[test]
    fn a_request_amending_an_item_that_is_not_waiting_notes_none_of_them() {
        let notes = "### Amend sp-y: One\n\ne\n### Amend sp-x: Two\n\ne\n";
        let (code, out) = super::apply_amends(
            "sp-r1",
            &::bead::amend_notes(&of(notes)),
            plane(bead::BeadState::Landed, "spira"),
            |_, _| panic!("no note"),
        )
        .unwrap();
        assert_eq!(code, super::REFUSED);
        assert!(
            out.contains("sp-x is LANDED, not a waiting item of spira"),
            "{out}"
        );
    }
    fn queued_json(id: &str) -> String {
        let r = crate::control::work_requests::WorkRequest {
            id: id.into(),
            bead: "sp-x".into(),
            actor: "a".into(),
            argv: vec![],
            stdin: None,
            bound_ms: 1,
            wait_ms: 0,
            state: "queued".into(),
            code: None,
            output: String::new(),
            truncated: false,
            queued_at: 0,
            started_at: None,
            finished_at: None,
            ask: None,
            answer: None,
        };
        serde_json::to_string(&vec![r]).unwrap()
    }

    #[test_id(tpnzgqu)]
    #[test]
    fn the_runner_keeps_polling_after_a_failed_list_and_takes_the_request_listed_next() {
        let lists = std::cell::Cell::new(0);
        let call = |args: &[&str]| -> (i32, String) {
            match args[1] {
                "list" => {
                    lists.set(lists.get() + 1);
                    if lists.get() == 1 {
                        (
                            2,
                            "cannot tell: Backend(\"read ended: held past max_read_ms (100 ms)\")"
                                .into(),
                        )
                    } else {
                        (0, queued_json("wr-1"))
                    }
                }
                _ => (0, String::new()),
            }
        };
        let started = std::cell::RefCell::new(Vec::new());
        let mut results = Vec::new();
        for _ in 0..2 {
            results.push(super::poll_once(&call, |id| started.borrow_mut().push(id)));
        }
        let err = results[0].clone().unwrap_err();
        assert!(
            err.contains("code 2") && err.contains("max_read_ms"),
            "{err}"
        );
        assert_eq!(results[1], Ok(1));
        assert_eq!(*started.borrow(), vec!["wr-1".to_string()]);
    }

    #[test_id(t0bcp04)]
    #[test]
    fn a_failure_is_logged_once_until_it_changes_and_recovery_is_logged_once() {
        let mut last = None;
        let down = Err("code 2: down".to_string());
        assert_eq!(
            super::poll_report(&mut last, &down).as_deref(),
            Some("code 2: down")
        );
        assert_eq!(super::poll_report(&mut last, &down), None);
        assert_eq!(
            super::poll_report(&mut last, &Err("code 3: other".to_string())).as_deref(),
            Some("code 3: other")
        );
        assert_eq!(
            super::poll_report(&mut last, &Ok(0)).as_deref(),
            Some("the queue answers again")
        );
        assert_eq!(super::poll_report(&mut last, &Ok(1)), None);
    }

    #[test_id(t1bq62h)]
    #[test]
    fn an_unparseable_list_is_a_failed_poll_not_an_empty_queue() {
        let call = |_: &[&str]| (0, "not json".to_string());
        let err = super::poll_once(&call, |_| {}).unwrap_err();
        assert!(
            err.contains("not the request list") && err.contains("not json"),
            "{err}"
        );
    }

    #[test_id(toxrvud)]
    #[test]
    fn a_failed_take_is_skipped() {
        let call = |args: &[&str]| {
            if args[1] == "list" {
                (0, queued_json("wr-2"))
            } else {
                (1, "not queued".into())
            }
        };
        assert_eq!(super::poll_once(&call, |_| panic!("not ours")), Ok(0));
    }
    #[test_id(tz7tibq)]
    #[test]
    fn every_verb_that_starts_a_program_is_recorded_and_the_reads_stay_in_the_service() {
        for verb in [
            "submit",
            "ack",
            "file-followup",
            "split",
            "blocked",
            "superseded-by",
            "groom",
            "incident",
            "sop",
            "census",
            "queue",
            "landing-pass",
            "strand",
            "hel",
            "mender",
            "file",
            "ask",
        ] {
            assert!(
                super::exec_verb(verb),
                "{verb} starts a program, so the scheduler runs it"
            );
        }
        for verb in [
            "show",
            "note",
            "done",
            "logs",
            "cite-check",
            "read",
            "list",
            "search",
            "open-items",
            "fence",
            "note-on",
            "label-add",
            "label-remove",
            "no-such-verb",
        ] {
            assert!(
                !super::exec_verb(verb),
                "{verb} starts no program in the service"
            );
        }
        assert!(
            super::exec_bound_ms("groom") >= super::exec_bound_ms("submit")
                && super::exec_bound_ms("submit") == super::TOOL_SECS * 1000
        );
    }

    #[test_id(t92nlou)]
    #[test]
    fn work_forge_is_an_unknown_verb_that_no_persona_may_run() {
        let args: Vec<String> = ["ami-push", "cand", "x", "--actor", "builder"]
            .iter()
            .map(|a| a.to_string())
            .collect();
        assert!(super::permitted(&super::op_key("forge", &args[..3]), Some("builder")).is_err());
        let mut argv = vec!["sp-me1".to_string(), "forge".to_string()];
        argv.extend(args);
        let (code, out) = super::dispatch(&argv);
        assert_eq!(code, super::CANNOT_TELL, "{out}");
        assert!(out.contains("unknown verb \"forge\""), "{out}");
    }

    fn cite_check_of(msg: &str, held: &[&str], store_down: bool) -> (i32, String) {
        let held: Vec<String> = held.iter().map(|h| h.to_string()).collect();
        let mut known = |ids: &[String]| {
            if store_down {
                Err("down".to_string())
            } else {
                Ok(ids.iter().filter(|i| held.contains(i)).cloned().collect())
            }
        };
        super::cmd_cite_check(
            "sp-me1",
            &[
                "-".into(),
                "--stdin".into(),
                msg.into(),
                "--actor".into(),
                "builder".into(),
            ],
            &mut known,
        )
    }

    #[test_id(t5mljbr)]
    #[test]
    fn cite_check_refuses_a_phantom_naming_the_id_and_the_fix() {
        let (code, out) = cite_check_of("sp-me1: x\n\nsee sp-zzzzzz", &["sp-me1"], false);
        assert_eq!(code, REFUSED);
        assert!(
            out.contains("this message cites sp-zzzzzz") && out.contains("reword"),
            "{out}"
        );
    }

    #[test_id(to3z58j)]
    #[test]
    fn cite_check_passes_fixture_tokens_and_real_beads() {
        assert_eq!(cite_check_of("see sp-a and sp-b", &[], false).0, 0);
        assert_eq!(cite_check_of("sp-me1: x", &["sp-me1"], false).0, 0);
    }

    #[test_id(tybotom)]
    #[test]
    fn every_persona_may_run_cite_check() {
        assert!(permitted("cite-check", Some("builder")).is_ok());
    }

    #[test_id(txvus53)]
    #[test]
    fn only_a_builder_may_run_stack_on() {
        assert!(permitted("stack-on", Some("builder")).is_ok());
        for other in ["groomer", "czar", "mender", "ops", "pilgrim"] {
            assert!(permitted("stack-on", Some(other)).is_err(), "{other}");
        }
        assert!(permitted("stack-on", None).is_err());
        assert!(super::gate(
            "stack-on",
            &["sp-sib".into(), "--actor".into(), "groomer".into()]
        )
        .is_err());
        assert!(super::gate(
            "stack-on",
            &["sp-sib".into(), "--actor".into(), "builder".into()]
        )
        .is_ok());
    }

    fn stacked_row(id: &str, state: bead::BeadState, tip: &str, depth: u32) -> bead::LifecycleRow {
        let mut r = bead::LifecycleRow::filed(id);
        r.state = state;
        r.tip = Some(tip.into());
        r.stack_depth = depth;
        r
    }

    #[test_id(t98a3bg)]
    #[test]
    fn the_first_step_refuses_what_the_record_step_would_and_names_an_exit_that_can_be_taken() {
        use self::bead::BeadState::{Done, Dropped, Landed, Submitted, Superseded};
        let mut own = stacked_row("sp-own", bead::BeadState::Working, "t", 1);
        own.stack = bead::Stack::from([("sp-old".to_string(), "o1".to_string())]);
        let adopt = |state, carried_depth: u32| {
            let sib = stacked_row("sp-sib", state, "s1", 0);
            super::stack_after_adopting(
                &own,
                Some("spira"),
                &sib,
                Some("spira"),
                &|_| Some(carried_depth),
                4,
            )
        };
        let (code, out) = adopt(Submitted, 4).unwrap_err();
        assert_eq!(code, REFUSED);
        assert!(out.contains("cap is 4"), "a carried entry counts: {out}");
        for state in [Landed, Superseded, Dropped, Done] {
            let (code, out) = adopt(state, 0).unwrap_err();
            assert_eq!(code, REFUSED);
            assert!(!out.contains("once it has submitted"), "{out}");
            assert!(out.contains("stacking on it"), "{out}");
        }
    }

    #[test_id(t0dgbtt)]
    #[test]
    fn adopting_a_submitted_sibling_records_its_tip_and_one_more_than_its_depth() {
        let own = stacked_row("sp-own", bead::BeadState::Working, "t", 0);
        let sib = stacked_row("sp-sib", bead::BeadState::Submitted, "s1", 1);
        let (stack, depth) =
            super::stack_after_adopting(&own, Some("spira"), &sib, Some("spira"), &|_| None, 4)
                .unwrap();
        assert_eq!(
            (stack, depth),
            (
                bead::Stack::from([("sp-sib".to_string(), "s1".to_string())]),
                2
            )
        );
    }

    #[test_id(t6jusbd)]
    #[test]
    fn adopting_again_replaces_the_moved_tip_and_keeps_the_other_prerequisites() {
        let mut own = stacked_row("sp-own", bead::BeadState::Working, "t", 1);
        own.stack = bead::Stack::from([
            ("sp-sib".to_string(), "old".to_string()),
            ("sp-other".to_string(), "o1".to_string()),
        ]);
        let sib = stacked_row("sp-sib", bead::BeadState::Certified, "new", 0);
        let (stack, depth) = super::stack_after_adopting(
            &own,
            Some("spira"),
            &sib,
            Some("spira"),
            &|id| (id == "sp-other").then_some(2),
            4,
        )
        .unwrap();
        assert_eq!(
            stack,
            bead::Stack::from([
                ("sp-sib".to_string(), "new".to_string()),
                ("sp-other".to_string(), "o1".to_string())
            ])
        );
        assert_eq!(depth, 3);
    }

    #[test_id(t0zsjr5)]
    #[test]
    fn adoption_is_refused_naming_the_exit_for_a_working_sibling_another_repository_or_the_cap() {
        let own = stacked_row("sp-own", bead::BeadState::Working, "t", 0);
        let adopt = |sib: &bead::LifecycleRow, repo: &str, max: u32| {
            super::stack_after_adopting(&own, Some("spira"), sib, Some(repo), &|_| None, max)
        };
        let (code, out) = adopt(
            &stacked_row("sp-sib", bead::BeadState::Working, "s", 0),
            "spira",
            4,
        )
        .unwrap_err();
        assert_eq!(code, REFUSED);
        assert!(
            out.contains("WORKING") && out.contains("once it has submitted"),
            "{out}"
        );
        let (code, out) = adopt(
            &stacked_row("sp-sib", bead::BeadState::Submitted, "s", 0),
            "elsewhere",
            4,
        )
        .unwrap_err();
        assert_eq!(code, REFUSED);
        assert!(out.contains("another repository"), "{out}");
        let (code, out) = adopt(
            &stacked_row("sp-sib", bead::BeadState::Submitted, "s", 4),
            "spira",
            4,
        )
        .unwrap_err();
        assert_eq!(code, REFUSED);
        assert!(out.contains("5 deep") && out.contains("cap is 4"), "{out}");
    }

    #[test_id(tklizzr)]
    #[test]
    fn an_adopted_branch_whose_merged_commits_name_the_submitted_sibling_is_not_refused_at_submit()
    {
        let commits = vec![
            (
                "a1".repeat(20),
                "sp-sib: the sibling's work".to_string(),
                "sp-sib: the sibling's work".to_string(),
            ),
            (
                "b2".repeat(20),
                "sp-own: mine".to_string(),
                "sp-own: mine".to_string(),
            ),
        ];
        let go = |state, repo: &str| {
            let sibling = stacked_row("sp-sib", state, "s1", 0);
            let in_flight = |id: &str| {
                id == "sp-sib" && super::row_in_flight(Some(repo), Some(&sibling), "spira")
            };
            finishing_refusal(
                "local/main",
                "tip1",
                "sp-own",
                Some("fork1"),
                &commits,
                &in_flight,
            )
        };
        for state in [
            bead::BeadState::Submitted,
            bead::BeadState::Certified,
            bead::BeadState::InDelivery,
        ] {
            assert_eq!(go(state, "spira"), None, "{state:?}");
        }
        let refused = go(bead::BeadState::Working, "spira")
            .expect("a WORKING sibling's commits are not in flight");
        assert!(refused.contains("sp-sib: the sibling's work"), "{refused}");
        assert!(
            go(bead::BeadState::Submitted, "elsewhere").is_some(),
            "nor is a sibling of another repository"
        );
    }

    #[test_id(tt5xh2s)]
    #[test]
    fn a_submit_on_an_adopted_stack_is_refused_once_the_sibling_was_sent_back_and_passes_while_it_waits(
    ) {
        let mut own = stacked_row("sp-own", bead::BeadState::Working, "t", 1);
        own.stack = bead::Stack::from([("sp-sib".to_string(), "s1".to_string())]);
        let at = |state, tip: &str| {
            let sibling = stacked_row("sp-sib", state, tip, 0);
            super::stack_evidence("sp-own", &own, &|_| Ok(Some(sibling.clone())))
        };
        assert_eq!(
            at(bead::BeadState::Submitted, "s1"),
            Ok(vec!["s1".to_string()])
        );
        for sent_back in [
            at(bead::BeadState::Rework, "s1"),
            at(bead::BeadState::Submitted, "s2"),
        ] {
            let (code, text) = sent_back.unwrap_err();
            assert_eq!(code, REFUSED);
            assert!(
                text.contains("base_withdrawn on sp-sib") && text.contains("work stack-on sp-sib"),
                "{text}"
            );
        }
        assert_eq!(
            super::stack_evidence("sp-own", &own, &|_| Err("store down".into()))
                .unwrap_err()
                .0,
            CANNOT_TELL
        );
        assert_eq!(
            super::stack_evidence(
                "sp-own",
                &stacked_row("sp-own", bead::BeadState::Working, "t", 0),
                &|_| panic!("no stack, no reads")
            ),
            Ok(vec![])
        );
    }

    const SIB_OWN: &str = "sp-own";
    const SUBMITTED_TIP: &str = "9999999999999999999999999999999999999999";

    /// The submit path over a real control store: `sp-own` is WORKING with `stack`, each sibling
    /// is where `siblings` put it, and git answers that `tip` holds exactly `held`.
    struct Stacked {
        store: crate::control::store::Store<state_store::MemBackend>,
        git_calls: std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>>,
        sibling_commit: std::cell::Cell<bool>,
        extra_commit: std::cell::RefCell<String>,
        landing_exit: std::cell::Cell<i32>,
    }

    fn tip_of(n: char) -> String {
        n.to_string().repeat(40)
    }

    impl Stacked {
        fn new(stack: &[(&str, char)], siblings: &[(&str, bead::BeadState, char)]) -> Stacked {
            use runtime::ports::VirtualClock;
            use state_store::{Config, Contract, MemBackend, Ports, Request};
            let store = crate::control::store::Store::new(
                Contract::open(
                    MemBackend::new(),
                    Ports::virtual_clock(&VirtualClock::new(0)),
                    Config {
                        min_lock_ttl_ms: 1_000,
                    },
                )
                .unwrap(),
                1_000,
            );
            let world = Stacked {
                store,
                git_calls: Default::default(),
                sibling_commit: Default::default(),
                extra_commit: Default::default(),
                landing_exit: std::cell::Cell::new(1),
            };
            let create = |id: &str, stack: bead::Stack| {
                assert!(!world
                    .store
                    .create(
                        id,
                        Some("harness"),
                        None,
                        100,
                        &Request::new(&format!("c-{id}"), "test", "t")
                    )
                    .unwrap());
                let stack_depth = u32::from(!stack.is_empty());
                world.apply(
                    id,
                    BeadEventKind::Claim {
                        holder: "dwarf-1".into(),
                        lease_until: crate::db::now_epoch() + 3_600,
                        stack: bead::Stack::new(),
                        stack_depth: 0,
                        stack_max_depth: 4,
                        persona: None,
                        directed: None,
                        account: None,
                        launch: None,
                    },
                );
                if stack_depth > 0 {
                    world.apply(
                        id,
                        BeadEventKind::StackOn {
                            stack,
                            stack_depth,
                            stack_max_depth: 4,
                        },
                    );
                }
            };
            for (id, _, tip) in siblings {
                create(id, bead::Stack::new());
                let recorded = stack
                    .iter()
                    .find(|(s, _)| s == id)
                    .map_or(*tip, |(_, t)| *t);
                world.apply(
                    id,
                    BeadEventKind::Submit {
                        tip: tip_of(recorded),
                    },
                );
            }
            create(
                SIB_OWN,
                stack
                    .iter()
                    .map(|(id, tip)| (id.to_string(), tip_of(*tip)))
                    .collect(),
            );
            for (id, state, tip) in siblings {
                if *state == bead::BeadState::Rework {
                    world.apply(
                        id,
                        BeadEventKind::GateRed {
                            tip: tip_of(*tip),
                            reason: lifecycle::reason::GateRedReason::SuitesFailed,
                            step: None,
                            message: None,
                            deny: None,
                        },
                    );
                } else {
                    world.apply(id, BeadEventKind::Submit { tip: tip_of(*tip) });
                    world.advance(id, *state, tip_of(*tip));
                }
            }
            world
        }

        fn advance(&self, id: &str, to: bead::BeadState, tip: String) {
            use self::bead::BeadState::{Certified, InDelivery, Landed};
            if matches!(to, Certified | InDelivery | Landed) {
                self.apply(
                    id,
                    BeadEventKind::GatePass {
                        tip,
                        gate_key: "k".into(),
                    },
                );
            }
            if matches!(to, InDelivery | Landed) {
                self.apply(id, BeadEventKind::Deliver);
            }
            if to == Landed {
                self.apply(
                    id,
                    BeadEventKind::Delivered {
                        merge_sha: "m".repeat(40),
                        proof: "p".into(),
                    },
                );
            }
        }

        fn apply(&self, id: &str, kind: BeadEventKind) {
            let (code, out) = crate::plane::Plane(&self.store).apply(id, "dwarf-1", &kind);
            assert_eq!(code, 0, "{id}: {out}");
        }

        fn row(&self, id: &str) -> bead::LifecycleRow {
            crate::plane::Plane(&self.store).bead(id).unwrap().unwrap()
        }

        fn submit(&self, held: &[char], ancestry_exit: Option<i32>) -> (i32, String) {
            self.submit_gated(held, ancestry_exit, None)
        }

        fn submit_gated(
            &self,
            held: &[char],
            ancestry_exit: Option<i32>,
            gate: Option<(i32, String)>,
        ) -> (i32, String) {
            let calls = self.git_calls.clone();
            let sibling = self.sibling_commit.get();
            let extra = self.extra_commit.borrow().clone();
            let landing_exit = self.landing_exit.get();
            let held: Vec<String> = held.iter().map(|c| tip_of(*c)).collect();
            let git = move |a: &[&str]| -> (i32, String) {
                calls
                    .borrow_mut()
                    .push(a.iter().map(|s| s.to_string()).collect());
                match a {
                    ["merge-base", "--is-ancestor", "local/main", _] => {
                        (landing_exit, String::new())
                    }
                    ["merge-base", "--is-ancestor", recorded, _] => (
                        ancestry_exit.unwrap_or(i32::from(!held.iter().any(|h| h == recorded))),
                        String::new(),
                    ),
                    ["merge-base", ..] => (0, "fork\n".into()),
                    ["log", ..] => (
                        0,
                        format!(
                            "{extra}{}{SUBMITTED_TIP}\x1fsp-own: mine\x1fsp-own: mine\x1e",
                            if sibling {
                                "aaaa1111\x1fsp-sib: theirs\x1fsp-sib: theirs\x1e"
                            } else {
                                ""
                            }
                        ),
                    ),
                    _ => (0, format!("{TREE}\n")),
                }
            };
            let plane = crate::plane::Plane(&self.store);
            let checkout = SubmitCheckout {
                landref: "local/main".into(),
                base_fq: "local/main".into(),
                remote: None,
                prefix: Ok("sp".into()),
                git: Box::new(git),
                fetch: Box::new(no_fetch),
            };
            let ports = SubmitPorts {
                checkout: Some(checkout),
                read: &|id| plane.bead(id).map_err(|e| format!("{e:?}")),
                in_flight: &|id| {
                    plane
                        .bead(id)
                        .ok()
                        .flatten()
                        .is_some_and(|r| super::state_in_flight(r.state))
                },
                known: &mut |ids| Ok(ids.to_vec()),
                call: &|a| self.call(a),
            };
            let gated = |_: &submit_steps::Preparation| gate.map_or(Ok(Vec::new()), Err);
            submit_tip(ports, SIB_OWN, SUBMITTED_TIP, "dwarf-1", gated).0
        }

        fn call(&self, a: &[String]) -> (i32, String) {
            match a.first().map(String::as_str) {
                Some("history") => crate::control::verbs::run(&self.store, a),
                _ => crate::plane::Plane(&self.store).read(a),
            }
        }

        fn recorded(&self) -> (bead::BeadState, Vec<(String, String)>, u32) {
            let row = self.row(SIB_OWN);
            (row.state, row.stack.into_iter().collect(), row.stack_depth)
        }

        fn merge_checked(&self) -> bool {
            self.git_calls
                .borrow()
                .iter()
                .any(|c| c.iter().any(|w| w == "merge-tree"))
        }
    }

    #[test_id(tvhk3ze)]
    #[test]
    fn a_retried_submit_of_the_tip_a_submitted_row_holds_answers_as_applied() {
        let w = Stacked::new(&[], &[]);
        w.apply(
            SIB_OWN,
            BeadEventKind::Submit {
                tip: SUBMITTED_TIP.into(),
            },
        );
        let before = w.row(SIB_OWN);
        let early = submit_steps::already_submitted(&|a| w.call(a), &before, SUBMITTED_TIP)
            .expect("the preflight read sees the Submit");
        let (code, text) = w.submit(&[], None);
        assert_eq!(code, 0, "{text}");
        assert_eq!(early.work_answer(), (0, text.clone()));
        assert!(
            text.contains(&format!(
                "{SIB_OWN} is already SUBMITTED at {SUBMITTED_TIP}"
            )) && text.contains("Submit seq "),
            "{text}"
        );
        assert_eq!(w.row(SIB_OWN), before);
    }

    #[test_id(tvucuf0)]
    #[test]
    fn a_submit_of_another_tip_on_a_submitted_row_names_the_state_the_tip_and_the_exit() {
        let w = Stacked::new(&[], &[]);
        let held = tip_of('c');
        w.apply(SIB_OWN, BeadEventKind::Submit { tip: held.clone() });
        let before = w.row(SIB_OWN);
        assert!(submit_steps::already_submitted(&|a| w.call(a), &before, SUBMITTED_TIP).is_none());
        let (code, text) = w.submit(&[], None);
        assert_eq!(code, REFUSED, "{text}");
        assert!(
            text.contains("SUBMITTED")
                && text.contains(&held)
                && text.contains("not the holder's to move")
                && !text.contains("no live claim to prepare"),
            "{text}"
        );
        assert_eq!(w.row(SIB_OWN), before);
    }

    #[test_id(tx0856x)]
    #[test]
    fn a_no_claim_answer_names_the_state_the_tip_and_the_exit_for_every_state() {
        let tip = tip_of('d');
        let mut row = bead::LifecycleRow::filed("sp-x");
        for (state, exit, text) in [
            (bead::BeadState::Ready, REFUSED, "claim it first"),
            (bead::BeadState::Rework, REFUSED, "claim it first"),
            (bead::BeadState::Working, CANNOT_TELL, "work show"),
            (
                bead::BeadState::Certified,
                REFUSED,
                "not the holder's to move",
            ),
        ] {
            row.state = state;
            row.tip = Some(tip_of('e'));
            let (code, msg) =
                submit_steps::no_claim_answer(&|_| (1, String::new()), &row, &tip).work_answer();
            assert_eq!(code, exit, "{state:?}: {msg}");
            assert!(
                msg.contains(state.as_str()) && msg.contains(&tip) && msg.contains(text),
                "{state:?}: {msg}"
            );
        }
        row.state = bead::BeadState::Submitted;
        row.tip = Some(tip.clone());
        let (code, msg) =
            submit_steps::no_claim_answer(&|_| (1, String::new()), &row, &tip).work_answer();
        assert_eq!(code, CANNOT_TELL, "{msg}");
    }

    #[test_id(tk9j5e4)]
    #[test]
    fn a_landed_prerequisite_is_dropped_from_a_branch_holding_the_landing_ref_whatever_tip_it_landed_at(
    ) {
        for landed_at in ['b', 'a'] {
            let w = Stacked::new(
                &[("sp-sib", 'a')],
                &[("sp-sib", bead::BeadState::Landed, landed_at)],
            );
            w.landing_exit.set(0);
            let (code, text) = w.submit(&['a'], None);
            assert_eq!(code, 0, "{landed_at}: {text}");
            assert_eq!(
                w.recorded(),
                (bead::BeadState::Submitted, vec![], 0),
                "{landed_at}"
            );
        }
    }

    #[test_id(tnmnb8y)]
    #[test]
    fn a_landed_prerequisite_that_moved_is_not_dropped_by_a_branch_lacking_the_landing_ref() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Landed, 'b')],
        );
        let (code, text) = w.submit(&['a'], None);
        assert_eq!(code, CANNOT_TELL, "{text}");
        assert!(text.contains("sp-sib has no record at"), "{text}");
        assert_eq!(w.recorded().0, bead::BeadState::Working);
        assert_eq!(w.recorded().1.len(), 1);
    }

    #[test_id(tec4csg)]
    #[test]
    fn a_landing_ref_that_cannot_be_read_does_not_drop_a_landed_prerequisite() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Landed, 'b')],
        );
        w.landing_exit.set(128);
        let (code, text) = w.submit(&['a'], None);
        assert_eq!(code, CANNOT_TELL, "{text}");
        assert_eq!(w.recorded().0, bead::BeadState::Working);
    }

    #[test_id(tz0esft)]
    #[test]
    fn a_branch_rebased_off_a_sent_back_prerequisite_submits_unstacked() {
        for (state, tip) in [
            (bead::BeadState::Rework, 'a'),
            (bead::BeadState::Submitted, 'b'),
        ] {
            let w = Stacked::new(&[("sp-sib", 'a')], &[("sp-sib", state, tip)]);
            let (code, text) = w.submit(&[], None);
            assert_eq!(code, 0, "{state:?}: {text}");
            assert_eq!(
                w.recorded(),
                (bead::BeadState::Submitted, vec![], 0),
                "{state:?}"
            );
        }
    }

    #[test_id(t6fw3sl)]
    #[test]
    fn a_branch_carrying_a_waiting_siblings_commits_is_refused_until_its_stack_names_it() {
        for state in [
            bead::BeadState::Submitted,
            bead::BeadState::Certified,
            bead::BeadState::InDelivery,
        ] {
            let w = Stacked::new(&[], &[("sp-sib", state, 'a')]);
            w.sibling_commit.set(true);
            let (code, text) = w.submit(&[], None);
            assert_eq!(code, REFUSED, "{state:?}: {text}");
            assert!(
                text.contains("sp-sib")
                    && text.contains("sp-sib: theirs")
                    && text.contains("work stack-on sp-sib"),
                "{state:?}: {text}"
            );
            assert_eq!(
                w.recorded(),
                (bead::BeadState::Working, vec![], 0),
                "{state:?}"
            );
        }
    }

    #[test_id(tf071v4)]
    #[test]
    fn a_refusal_names_every_unstacked_sibling_with_its_exit_and_a_commit_naming_the_item_too_is_not_judged(
    ) {
        let w = Stacked::new(
            &[],
            &[
                ("sp-sib", bead::BeadState::Submitted, 'a'),
                ("sp-two", bead::BeadState::Certified, 'b'),
            ],
        );
        w.sibling_commit.set(true);
        *w.extra_commit.borrow_mut() =
            "bbbb2222\x1fsp-two: theirs\x1fsp-two: theirs\x1e".to_string();
        let (code, text) = w.submit(&[], None);
        assert_eq!(code, REFUSED, "{text}");
        assert!(
            text.contains("sp-sib (SUBMITTED)")
                && text.contains("sp-two (CERTIFIED)")
                && text.contains("`work stack-on sp-sib` and `work stack-on sp-two`"),
            "{text}"
        );
        let w = Stacked::new(&[], &[("sp-sib", bead::BeadState::Submitted, 'a')]);
        *w.extra_commit.borrow_mut() =
            "cccc3333\x1fsp-own: with sp-sib\x1fsp-own: with sp-sib\x1e".to_string();
        assert_eq!(
            w.submit(&[], None).0,
            0,
            "a commit naming the item is its own"
        );
    }

    #[test_id(tdtomd7)]
    #[test]
    fn a_sibling_whose_row_cannot_be_read_is_cannot_tell() {
        let commits = [commit("aaa1bbb2", "sp-sib: theirs\n")];
        let stack = BranchStack {
            ids: &[],
            tips: &[],
            read: &|_| Err("store down".into()),
        };
        let (code, text) =
            unstacked_sibling_refusal(&commits, "sp-own", &stack, &|_| true).unwrap();
        assert_eq!(code, CANNOT_TELL);
        assert!(text.contains("sp-sib"), "{text}");
    }

    #[test_id(th1t7bd)]
    #[test]
    fn a_branch_carrying_a_landed_siblings_commits_submits() {
        let w = Stacked::new(&[], &[("sp-sib", bead::BeadState::Landed, 'a')]);
        w.sibling_commit.set(true);
        let (code, text) = w.submit(&[], None);
        assert_eq!(code, 0, "{text}");
    }

    #[test_id(to146lb)]
    #[test]
    fn a_branch_carrying_the_commits_of_a_stacked_prerequisite_submits() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Submitted, 'a')],
        );
        w.sibling_commit.set(true);
        let (code, text) = w.submit(&['a'], None);
        assert_eq!(code, 0, "{text}");
    }

    #[test_id(tbls9pu)]
    #[test]
    fn a_submit_keeps_only_the_prerequisites_its_branch_holds() {
        let w = Stacked::new(
            &[("sp-kept", 'c'), ("sp-sib", 'a')],
            &[
                ("sp-kept", bead::BeadState::Submitted, 'c'),
                ("sp-sib", bead::BeadState::Rework, 'a'),
            ],
        );
        let (code, text) = w.submit(&['c'], None);
        assert_eq!(code, 0, "{text}");
        assert_eq!(
            w.recorded(),
            (
                bead::BeadState::Submitted,
                vec![("sp-kept".to_string(), tip_of('c'))],
                1
            )
        );
        assert!(!w.merge_checked(), "a stack remains");
        let log = w
            .git_calls
            .borrow()
            .iter()
            .find(|c| c[0] == "log")
            .cloned()
            .unwrap();
        assert!(
            log.contains(&format!("^{}", tip_of('c')))
                && !log.contains(&format!("^{}", tip_of('a'))),
            "{log:?}"
        );
    }

    #[test_id(t5c8izq)]
    #[test]
    fn the_recorded_depth_is_one_over_the_deepest_prerequisite_kept() {
        let mut own = stacked_row(SIB_OWN, bead::BeadState::Working, "t", 3);
        own.stack = bead::Stack::from([
            ("sp-kept".to_string(), tip_of('c')),
            ("sp-sib".to_string(), tip_of('a')),
        ]);
        let read = |id: &str| Ok(Some(stacked_row(id, bead::BeadState::Submitted, "t", 1)));
        let git = |a: &[&str]| (i32::from(a[2] != tip_of('c')), String::new());
        let held = held_stack(&own, SUBMITTED_TIP, Some(&git), "local/main", &read).unwrap();
        assert_eq!((held.stack.len(), held.stack_depth), (1, 2));
    }

    #[test_id(ttejc6m)]
    #[test]
    fn a_submit_a_later_check_refuses_keeps_the_recorded_stack() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Rework, 'a')],
        );
        let before = w.row(SIB_OWN);
        let refusal = (REFUSED, "refused: lint".to_string());
        assert_eq!(w.submit_gated(&[], None, Some(refusal.clone())), refusal);
        assert_eq!(w.row(SIB_OWN), before);
    }

    #[test_id(tdnm8yj)]
    #[test]
    fn a_current_prerequisite_the_branch_does_not_hold_is_dropped_and_the_merge_check_runs() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Submitted, 'a')],
        );
        let (code, text) = w.submit(&[], None);
        assert_eq!(code, 0, "{text}");
        assert_eq!(w.recorded(), (bead::BeadState::Submitted, vec![], 0));
        assert!(w.merge_checked(), "{:?}", w.git_calls.borrow());
    }

    #[test_id(tvcg1sy)]
    #[test]
    fn a_landing_base_that_advances_during_the_checks_is_prepared_again_once_without_rerunning_them(
    ) {
        let w = Stacked::new(&[], &[]);
        let bases = std::rc::Rc::new(std::cell::Cell::new(0));
        let merge_trials = std::rc::Rc::new(std::cell::Cell::new(0));
        let (git_bases, git_trials) = (bases.clone(), merge_trials.clone());
        let git = move |a: &[&str]| -> (i32, String) {
            match a {
                ["rev-parse", "--verify", "--end-of-options", what] if *what == "local/main" => {
                    let n = git_bases.get();
                    git_bases.set(n + 1);
                    (0, format!("{}\n", tip_of(if n < 2 { 'b' } else { 'c' })))
                }
                _ if a.contains(&"merge-tree") => {
                    git_trials.set(git_trials.get() + 1);
                    (0, format!("{TREE}\n"))
                }
                ["merge-base", ..] => (0, "fork\n".into()),
                ["log", ..] => (
                    0,
                    format!("{SUBMITTED_TIP}\x1fsp-own: mine\x1fsp-own: mine\x1e"),
                ),
                _ => (0, format!("{TREE}\n")),
            }
        };
        let plane = crate::plane::Plane(&w.store);
        let ports = SubmitPorts {
            checkout: Some(SubmitCheckout {
                landref: "local/main".into(),
                base_fq: "local/main".into(),
                remote: None,
                prefix: Ok("sp".into()),
                git: Box::new(git),
                fetch: Box::new(no_fetch),
            }),
            read: &|id| plane.bead(id).map_err(|e| format!("{e:?}")),
            in_flight: &|_| false,
            known: &mut |ids| Ok(ids.to_vec()),
            call: &|a| plane.read(a),
        };
        let ran = std::cell::Cell::new(0);
        let gates = |prep: &submit_steps::Preparation| {
            ran.set(ran.get() + 1);
            bases.set(2);
            Ok(vec![submit_steps::Evidence {
                check: "lint".into(),
                tree: prep.tree.clone(),
                exit: 0,
                summary: "ok".into(),
                output_ref: None,
            }])
        };
        let (code, text) = submit_tip(ports, SIB_OWN, SUBMITTED_TIP, "dwarf-1", gates).0;
        assert_eq!(code, 0, "{text}");
        assert_eq!((ran.get(), merge_trials.get()), (1, 2));
        assert_eq!(w.recorded().0, bead::BeadState::Submitted);
    }

    #[test_id(tvzzdnq)]
    #[test]
    fn a_submit_whose_ancestry_cannot_be_read_cannot_tell_and_leaves_the_row() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Rework, 'a')],
        );
        let before = w.row(SIB_OWN);
        let (code, text) = w.submit(&[], Some(128));
        assert_eq!(code, CANNOT_TELL, "{text}");
        assert!(
            text.starts_with("cannot tell:") && text.contains("128"),
            "{text}"
        );
        assert_eq!(w.row(SIB_OWN), before);
    }

    #[test_id(t7ppg3a)]
    #[test]
    fn a_branch_that_still_holds_a_withdrawn_tip_is_refused_base_withdrawn() {
        let w = Stacked::new(
            &[("sp-sib", 'a')],
            &[("sp-sib", bead::BeadState::Rework, 'a')],
        );
        let before = w.row(SIB_OWN);
        assert_eq!(
            w.submit(&['a'], None),
            (
                REFUSED,
                base_withdrawn_refusal(SIB_OWN, &["sp-sib".to_string()])
            )
        );
        assert_eq!(w.row(SIB_OWN), before);
    }

    #[test_id(tlfc4oz)]
    #[test]
    fn cite_check_cannot_tell_when_the_store_errs() {
        assert_eq!(cite_check_of("sp-me1: x", &[], true).0, CANNOT_TELL);
    }

    #[test_id(trazvhp)]
    #[test]
    fn a_pilgrims_follow_up_is_filed_into_the_builder_partition_but_a_split_stays_put() {
        let runes = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("runes");
        let at = |p: &str| spira_config::runes::followup_persona_in(&runes, p).unwrap();
        assert_eq!(at("pilgrim"), "builder");
        assert_eq!(at("builder"), "builder");
        assert_eq!(at("ops"), "ops");
        assert_eq!(super::filed_as("split", "pilgrim").unwrap(), "pilgrim");
    }

    #[test_id(t7mz1cy)]
    #[test]
    fn a_prerequisite_split_is_filed_unparented_and_the_bound_bead_waits_on_it() {
        let tie = super::binding(&super::Filing {
            verb: "split",
            prerequisite: true,
            ..filing()
        });
        assert_eq!(
            tie,
            super::Binding {
                parent: None,
                came_from: Some("sp-b0"),
                split_label: false,
                edge: Some((super::End::Bound, super::End::New))
            }
        );
    }

    #[test_id(t7mbnih)]
    #[test]
    fn a_plain_split_is_a_parented_split_child_with_no_edge() {
        let tie = super::binding(&super::Filing {
            verb: "split",
            ..filing()
        });
        assert_eq!(
            tie,
            super::Binding {
                parent: Some("sp-b0"),
                came_from: None,
                split_label: true,
                edge: None
            }
        );
    }

    #[test_id(tdun5mw)]
    #[test]
    fn a_pilgrims_follow_up_is_bound_unparented_with_the_bound_bead_waiting() {
        let tie = super::binding(&super::Filing {
            actor: "pilgrim",
            ..filing()
        });
        assert_eq!(
            tie,
            super::Binding {
                parent: None,
                came_from: None,
                split_label: false,
                edge: Some((super::End::Bound, super::End::New))
            }
        );
    }

    #[test_id(ta6ed0r)]
    #[test]
    fn an_after_landing_filing_is_unparented_and_waits_on_the_bound_bead() {
        for verb in ["split", "file-followup"] {
            let tie = super::binding(&super::Filing {
                verb,
                after_landing: true,
                ..filing()
            });
            assert_eq!(
                tie,
                super::Binding {
                    parent: None,
                    came_from: None,
                    split_label: false,
                    edge: Some((super::End::New, super::End::Bound))
                },
                "{verb}"
            );
        }
    }

    /// Runs `file_and_bind` over a store that records each call; `edge` is what adding it answers.
    fn bound_calls(f: &super::Filing, edge: Result<(), String>) -> ((i32, String), Vec<String>) {
        let calls = std::cell::RefCell::new(Vec::new());
        let said = |c: String| calls.borrow_mut().push(c);
        let out = super::file_and_bind(
            f,
            |_, parent, _, came_from| {
                let origin = came_from.map_or(String::new(), |c| format!(" came_from={c}"));
                said(format!("file parent={parent:?}{origin}"));
                Ok("sp-new".to_string())
            },
            |_, _| Ok(()),
            |_| (0, String::new()),
            |id, label| {
                said(format!("label {id} {label}"));
                Ok(())
            },
            |blocked, blocker| {
                said(format!("block {blocked} on {blocker}"));
                edge
            },
        );
        (out, calls.into_inner())
    }

    #[test_id(tdx8kfm)]
    #[test]
    fn a_filing_makes_exactly_the_store_calls_its_binding_names() {
        let split = || super::Filing {
            verb: "split",
            ..filing()
        };
        let (out, calls) = bound_calls(
            &super::Filing {
                prerequisite: true,
                ..split()
            },
            Ok(()),
        );
        assert_eq!(out, (0, "sp-new".to_string()));
        assert_eq!(
            calls,
            ["file parent=None came_from=sp-b0", "block sp-b0 on sp-new"]
        );
        let (_, calls) = bound_calls(&split(), Ok(()));
        assert_eq!(
            calls,
            ["file parent=Some(\"sp-b0\")", "label sp-new split-child"]
        );
        let (_, calls) = bound_calls(
            &super::Filing {
                after_landing: true,
                ..split()
            },
            Ok(()),
        );
        assert_eq!(calls, ["file parent=None", "block sp-new on sp-b0"]);
    }

    #[test_id(t69k3ex)]
    #[test]
    fn a_refused_edge_says_which_bead_could_not_be_made_to_wait() {
        let split = || super::Filing {
            verb: "split",
            ..filing()
        };
        let ((code, out), _) = bound_calls(
            &super::Filing {
                prerequisite: true,
                ..split()
            },
            Err("no".into()),
        );
        assert_eq!(code, super::CANNOT_TELL);
        assert!(out.contains("sp-new was filed but sp-b0 could not be made to wait on it (do not file it again; add the dependency): no"), "{out}");
        let ((_, out), _) = bound_calls(
            &super::Filing {
                after_landing: true,
                ..split()
            },
            Err("no".into()),
        );
        assert!(
            out.contains("sp-new was filed but could not be made to wait on sp-b0"),
            "{out}"
        );
    }

    #[test_id(tnohsgp)]
    #[test]
    fn a_prerequisite_from_an_incident_lane_is_refused_with_a_way_through() {
        let why = super::incident_lane_refusal("ops", "scope,incident-x", "incident-x").unwrap();
        assert!(
            why.contains("nothing was filed") && why.contains("work blocked"),
            "{why}"
        );
        assert_eq!(
            super::incident_lane_refusal("builder", "scope,plan", "incident-x"),
            None
        );
        assert_eq!(super::incident_lane_refusal("builder", "", ""), None);
    }

    // No --for: a call that slips past the flag refusals stops here and files nothing.
    #[test_id(tn62wt6)]
    #[test]
    fn contradictory_or_misplaced_prerequisite_flags_are_refused_before_anything_is_filed() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (code, out) = super::cmd_file(
            "sp-b0",
            &v(&["t", "--prerequisite", "--after-landing"]),
            "split",
        );
        assert_eq!(code, super::REFUSED, "{out}");
        assert!(
            out.contains("--prerequisite") && out.contains("--after-landing"),
            "{out}"
        );
        let (code, out) = super::cmd_file("sp-b0", &v(&["t", "--prerequisite"]), "file-followup");
        assert_eq!(code, super::REFUSED, "{out}");
        assert!(out.contains("work split --prerequisite"), "{out}");
    }

    #[test_id(t6kzjhm)]
    #[test]
    fn a_pilgrims_follow_up_blocks_the_bound_bead_on_the_new_one_and_a_builders_does_not() {
        assert_eq!(
            super::blocking_edge("file-followup", "pilgrim", "sp-walk", "sp-new"),
            Some(("sp-walk", "sp-new"))
        );
        assert_eq!(
            super::blocking_edge("file-followup", "builder", "sp-b", "sp-new"),
            None
        );
        assert_eq!(
            super::blocking_edge("split", "pilgrim", "sp-walk", "sp-new"),
            None
        );
    }

    /// The `work` operations a prompt `line` names that `persona` may not run.
    fn refused_ops(persona: &str, line: &str) -> Vec<String> {
        let bare = |w: &str| {
            w.trim_matches(|c: char| "`'\"(),.:;".contains(c))
                .to_string()
        };
        let mut words = line.split_whitespace();
        let mut refused = vec![];
        while let Some(w) = words.next() {
            if bare(w) != "work" {
                continue;
            }
            let Some(verb) = words.next().map(bare) else {
                break;
            };
            let verb = verb.as_str();
            if !BOUND_VERBS.contains(&verb) && !LANE_VERBS.contains(&verb) {
                continue;
            }
            let mut after = words.clone();
            let mut sub: Vec<String> = vec![];
            if let Some(first) = after.next() {
                sub.push(bare(first));
                // Only a `<placeholder>` inside the same code span is an argument; prose is not.
                let second = after.next().filter(|_| !first.ends_with('`'));
                sub.extend(second.map(bare).filter(|w| w.starts_with('<')));
            }
            let op = super::op_key(verb, &sub);
            let op = if ALLOW.iter().any(|(k, _)| *k == op) {
                op
            } else {
                verb.to_string()
            };
            if super::permitted(&op, Some(persona)).is_err() {
                refused.push(op);
            }
        }
        refused
    }

    #[test_id(teydjmi)]
    #[test]
    fn the_landing_ref_a_serving_show_prints_is_read_from_ref_files_not_from_git() {
        // No object store: git would call this no repository at all.
        let d = testkit::TempDir::new("landing-name");
        let refs = d.join(".git/refs");
        std::fs::create_dir_all(refs.join("heads")).unwrap();
        std::fs::create_dir_all(refs.join("remotes/local")).unwrap();
        std::fs::write(refs.join("heads/trunk"), format!("{}\n", "a".repeat(40))).unwrap();
        std::fs::write(
            refs.join("remotes/local/main"),
            format!("{}\n", "b".repeat(40)),
        )
        .unwrap();
        std::fs::write(d.join(".git/config"), "[core]\n").unwrap();
        std::fs::write(d.join(".git/HEAD"), "ref: refs/heads/trunk\n").unwrap();
        let name = |base: Option<&str>| super::landing_name(base.map(String::from), "r", d.path());
        assert_eq!(name(Some("local/main")).unwrap(), "local/main");
        assert_eq!(name(None).unwrap(), "trunk");
        let why = name(Some("local/gone")).unwrap_err();
        assert!(why.contains("local/gone"), "{why}");
        std::fs::write(d.join(".git/config"), "[remote \"local\"]\n").unwrap();
        std::fs::write(
            refs.join("remotes/local/HEAD"),
            "ref: refs/remotes/local/main\n",
        )
        .unwrap();
        assert_eq!(name(None).unwrap(), "local/main");
    }

    #[test_id(tkus0um)]
    #[test]
    fn the_live_source_check_reads_a_landing_ref_from_a_checkout_git_cannot_read() {
        use crate::source_check::{Live, World as _};
        let d = testkit::TempDir::new("landing-live");
        let root = d.join("r");
        std::fs::create_dir_all(root.join(".git/refs/heads/local")).unwrap();
        std::fs::write(
            root.join(".git/refs/heads/local/main"),
            format!("{}\n", "a".repeat(40)),
        )
        .unwrap();
        let map = d.join("rows");
        std::fs::write(&map, format!("r|{}|push|local/main||\n", root.display())).unwrap();
        let toml = spira_config::process::fixture_toml(
            &d,
            &[
                ("SPIRA_REPO_MAP", &map.display().to_string()),
                ("SPIRA_HOME_REPO", "spira"),
            ],
        );
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        assert_eq!(Live.landing_ref("r").unwrap(), "local/main");
    }

    #[test_id(tit37ci)]
    #[test]
    fn a_serving_broker_keeps_a_show_and_records_every_verdict_for_the_scheduler() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let recorded = |w: &[&str]| super::recorded_for_scheduler("source-verdict", &words(w));
        assert!(!recorded(&["show", "--actor", "source-check"]));
        assert!(!recorded(&[
            "show",
            "--part",
            "2",
            "--packet",
            "ab",
            "--actor",
            "source-check"
        ]));
        assert!(!recorded(&["show", "sp-x", "--actor", "dwarf"]));
        for verdict in [&["match"][..], &["gaps", "1"]] {
            let mut call = verdict.to_vec();
            call.extend(["--stdin", "ledger", "--actor", "source-check"]);
            assert!(recorded(&call), "{verdict:?}");
        }
    }

    #[test_id(t3p81zl)]
    #[test]
    fn a_pass_show_named_in_prose_is_still_checked_as_the_pass_show() {
        for line in [
            "`work source-verdict show` prints the packet",
            "run work source-verdict show then judge",
            "`work source-verdict show` <request> is yours",
        ] {
            assert_eq!(refused_ops("builder", line), ["source-verdict"], "{line}");
        }
        let read = "what `work source-verdict show <request>` prints.";
        assert!(refused_ops("builder", read).is_empty());
    }

    #[test_id(tiifcmo)]
    #[test]
    fn every_work_verb_a_persona_prompt_names_is_in_that_personas_allow_row() {
        let runes = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("runes");
        let mut bad = vec![];
        for e in std::fs::read_dir(&runes).unwrap().flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("md") {
                continue;
            }
            let persona = path.file_stem().unwrap().to_string_lossy().into_owned();
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                bad.extend(
                    refused_ops(&persona, line)
                        .into_iter()
                        .map(|op| format!("{persona}.md: `work {op}`")),
                );
            }
        }
        bad.sort();
        bad.dedup();
        assert!(
            bad.is_empty(),
            "prompt names verbs its persona may not run: {bad:?}"
        );
    }

    #[test_id(trq4c92)]
    #[test]
    fn the_pilgrims_contract_files_defects_with_the_verb_the_broker_admits() {
        let md = std::fs::read_to_string(
            spira_config::resolve::locate_home_for_process()
                .unwrap()
                .join("runes/pilgrim.md"),
        )
        .unwrap();
        assert!(md.contains("work file-followup \""));
        assert!(!md
            .lines()
            .any(|l| l.trim_start().starts_with("work file \"")));
    }

    #[test_id(ttsc70u)]
    #[test]
    fn a_unit_red_on_base_must_name_a_bead_that_exists_and_leaves_a_note_line() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let has = |known: &'static str| move |id: &str| Ok(id == known);
        let args = v(&[
            "--unit-red-on-base",
            "sp-base1",
            "--unit-red-tests",
            "a::bad,b::worse",
        ]);
        let line = super::unit_red_line(&args, "sp-me", &has("sp-base1"))
            .unwrap()
            .unwrap();
        assert!(
            line.contains("sp-base1") && line.contains("a::bad,b::worse"),
            "{line}"
        );
        let err = super::unit_red_line(
            &v(&["--unit-red-on-base", "sp-ghost"]),
            "sp-me",
            &has("sp-base1"),
        )
        .unwrap_err();
        assert!(
            matches!(&err, super::UnitRedError::Refused(m) if m.contains("sp-ghost") && m.contains("does not exist")),
            "{err:?}"
        );
        assert!(
            super::unit_red_line(&v(&["--unit-red-on-base", "sp-me"]), "sp-me", &has("sp-me"))
                .is_err()
        );
        assert!(
            super::unit_red_line(&v(&["--unit-red-on-base"]), "sp-me", &has("sp-base1")).is_err()
        );
        assert_eq!(
            super::unit_red_line(&v(&["--met", "x"]), "sp-me", &has("sp-base1")),
            Ok(None)
        );
    }

    #[test_id(t53i73c)]
    #[test]
    fn a_calls_body_names_its_failure() {
        let body = "  spec: /x/y.json\n  Batch: r-1\n  Pass: 2\n  Suite: test-a.sh\n";
        assert_eq!(
            super::calls_failure(body),
            Some(("r-1".into(), 2, "test-a.sh".into()))
        );
        assert_eq!(super::calls_failure("an integrate calls"), None);
    }

    #[test_id(t2oncv2)]
    #[test]
    fn a_release_after_an_ask_is_seen_and_a_plain_release_is_not() {
        let h = |xs: &[(&str, &str)]| {
            xs.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect::<Vec<_>>()
        };
        let ask = r#"{"Hold":{"cause":"operator-question","detail":"q"}}"#;
        assert!(released_on_ask(&h(&[
            ("Claim", "{}"),
            ("Hold", ask),
            ("Release", "\"Release\"")
        ])));
        assert!(!released_on_ask(&h(&[
            ("Claim", "{}"),
            ("Release", "\"Release\"")
        ])));
        assert!(
            !released_on_ask(&h(&[("Claim", "{}"), ("Hold", ask)])),
            "an ask still held is refused by the machine itself"
        );
        assert!(!released_on_ask(&h(&[
            ("Release", "\"Release\""),
            ("Hold", ask)
        ])));
    }

    #[test_id(t5nfw7o)]
    #[test]
    fn a_child_names_its_repo_and_never_inherits_the_parents() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(child_repo(&v(&["dumpstar browse tiles"])).is_err());
        assert!(child_repo(&v(&["t", "--repo"])).is_err());
        assert!(child_repo(&v(&["t", "--repo", "--after-landing"])).is_err());
        assert_eq!(
            child_repo(&v(&["t", "--repo", "dumpstar"])).unwrap(),
            "dumpstar"
        );
    }

    #[test_id(tag3p83)]
    #[test]
    fn a_line_of_prose_or_a_truncated_prefix_is_not_a_bead_id() {
        for bad in [
            "SPIRA_BEAD_LANE_OVERRIDE=1",
            "bead:",
            "override:",
            "sp-",
            "sp",
            "",
            "sp-a b",
            "sp-x/y",
            "x-abc",
        ] {
            assert!(!is_bead_id("sp", bad), "{bad:?}");
        }
        for ok in ["sp-b411iv", "sp-b411iv.1"] {
            assert!(is_bead_id("sp", ok), "{ok}");
        }
    }

    #[test_id(t4dm530)]
    #[test]
    fn a_lane_verb_judges_bead_ids_by_the_configured_prefix() {
        assert_eq!(
            plan("zz", "dep-add", "-", &call(&["zz-a1", "zz-b2"], "pilgrim")).unwrap(),
            vec![tool("bead.sh", &["dep", "add", "zz-a1", "zz-b2"])]
        );
        assert!(plan("zz", "dep-add", "-", &call(&["sp-a1", "sp-b2"], "pilgrim")).is_err());
        let asked = plan(
            "zz",
            "ask",
            "zz-q1",
            &call(
                &[
                    "--subject",
                    "May I?",
                    "--kind",
                    "question",
                    "--default",
                    "no",
                ],
                "builder",
            ),
        )
        .unwrap();
        let Step::Ask {
            args, classify_as, ..
        } = &asked[0]
        else {
            panic!("not an ask: {asked:?}")
        };
        assert!(
            args.windows(2).any(|w| w == ["--bead", "zz-q1"]),
            "{args:?}"
        );
        assert_eq!(classify_as, "zz-q1");
        assert_eq!(
            asked[1],
            Step::AskHold {
                bead: s("zz-q1"),
                question: s("May I?")
            }
        );
    }

    #[test_id(tsay6eg)]
    #[test]
    fn an_empty_prefix_matches_nothing_and_the_prefix_ignores_case() {
        for bad in ["sp-a1", "-a1"] {
            assert!(!is_bead_id("", bad), "{bad:?}");
        }
        assert!(is_bead_id("ZZ", "zz-a.1"));
    }

    /// mail's lint: a body line naming a bead must say, in at least four other words, what the work is.
    fn bare_id_lines(body: &str) -> Vec<String> {
        body.lines()
            .filter(|l| l.contains("sp-"))
            .filter(|l| {
                l.split_whitespace()
                    .filter(|w| {
                        !w.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                            .starts_with("sp-")
                    })
                    .count()
                    < 4
            })
            .map(str::to_string)
            .collect()
    }

    #[test_id(t3a3vvw)]
    #[test]
    fn a_supersede_ask_describes_each_bead_it_names_and_argues_its_class() {
        let body = supersede_ask_body(
            "sp-old1",
            "fix the gate",
            "sp-new2",
            "the gate rewrite",
            Some("abc1234 (spira: land sp-new2)"),
        );
        assert_eq!(bare_id_lines(&body), Vec::<String>::new(), "{body}");
        for want in [
            "fix the gate",
            "the gate rewrite",
            "abc1234",
            "## Question\n",
            "## Default\n",
            "## Class basis\n",
            "## What was read\n",
        ] {
            assert!(body.contains(want), "{want:?} missing from {body}");
        }
        let unlanded = supersede_ask_body("sp-old1", "", "sp-new2", "t", None);
        assert_eq!(bare_id_lines(&unlanded), Vec::<String>::new(), "{unlanded}");
        assert!(unlanded.contains("No landing commit"));
        assert!(
            !bare_id_lines("## Question\nsp-old1 sp-new2?\n").is_empty(),
            "POSITIVE CONTROL: the lint shape catches a bare-id line"
        );
    }

    #[test_id(tf7n4ar)]
    #[test]
    fn a_supersede_request_asks_the_operator_only_when_the_successor_is_not_landed() {
        use lifecycle::bead::BeadState::{Dropped, Landed, Ready, Submitted, Superseded, Working};
        let row = |state| {
            let mut r = bead::LifecycleRow::filed("sp-new2");
            r.state = state;
            r
        };
        assert!(
            !supersede_needs_ask(Some(&row(Landed))),
            "LANDED: the supersede duty confirms it"
        );
        for state in [Ready, Working, Submitted, Superseded, Dropped] {
            assert!(supersede_needs_ask(Some(&row(state))), "{state:?}");
        }
        assert!(supersede_needs_ask(None), "no row");
    }

    #[test_id(t17aspn)]
    #[test]
    fn a_blocked_ask_is_one_mail_delivers_to_the_operator() {
        let (question, default) = ("Has the Control run passed?", "wait for it");
        let body = super::blocked_ask_body(
            question,
            default,
            "retiring a running unit is policy",
            "no statute names this unit",
        );
        assert_eq!(
            mail::cmds::operator_refusal("question", default, "policy", &body, ""),
            None,
            "{body}"
        );
        let kinds = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("mail/kinds");
        let input = mail::lint::LintInput {
            kind: "question",
            subject: question,
            default,
            from: "builder <builder@spira>",
            urgent: false,
            body: &body,
            digest: false,
        };
        assert_eq!(
            mail::lint::lint_check(&input, &kinds, "sp"),
            Ok(()),
            "{body}"
        );
        let led = mail::lint::LintInput {
            subject: "sp-abcd1 has the Control run passed?",
            ..input
        };
        let refused = mail::lint::lint_check(&led, &kinds, "sp").unwrap_err();
        assert!(
            refused.contains("Subject leads with a bead id"),
            "POSITIVE CONTROL: {refused}"
        );
    }

    #[test_id(txxgymk)]
    #[test]
    fn a_blocked_call_without_its_question_or_default_is_refused_with_the_usage() {
        let dir = testkit::TempDir::new("blocked-no-question");
        let _env = testkit::env(&[(
            "SPIRA_MAIL_SH",
            Some(&dir.path().join("mail").to_string_lossy()),
        )]);
        let calls: [&[&str]; 3] = [
            &[""],
            &["--default", "wait for it"],
            &["Has the Control run passed?"],
        ];
        for call in calls {
            let args: Vec<String> = call
                .iter()
                .chain(&["--actor", "builder"])
                .map(|a| a.to_string())
                .collect();
            let (code, out) = super::cmd_blocked("sp-x", &args);
            assert_eq!(code, super::CANNOT_TELL, "{call:?}: {out}");
            assert!(out.ends_with(super::BLOCKED_USAGE), "{call:?}: {out}");
        }
    }

    #[test_id(tvpek5o)]
    #[test]
    fn an_untriggered_groom_ask_passes_mails_lint() {
        let (subject, default, body) = super::untriggered_groom_ask("sp-abc123");
        let kinds = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("mail/kinds");
        let lint = |subject: &str| {
            let input = mail::lint::LintInput {
                from: "groomer <groomer@spira>",
                subject,
                kind: "question",
                default: &default,
                urgent: false,
                body: &body,
                digest: false,
            };
            mail::lint::lint_check(&input, &kinds, "sp")
        };
        let refused = lint("sp-abc123 was claimed by the groomer").unwrap_err();
        assert!(
            refused.contains("Subject leads with a bead id"),
            "POSITIVE CONTROL: {refused}"
        );
        assert_eq!(lint(&subject), Ok(()), "{body}");
        assert!(!subject.starts_with("sp-abc123"), "{subject}");
        assert!(body.contains("sp-abc123"), "{body}");
    }

    #[test_id(tfh9r32)]
    #[test]
    fn a_blocked_call_without_its_class_or_basis_is_refused_before_anything_is_sent() {
        let dir = testkit::TempDir::new("blocked-no-mail");
        let _env = testkit::env(&[(
            "SPIRA_MAIL_SH",
            Some(&dir.path().join("mail").to_string_lossy()),
        )]);
        let base = ["Has the Control run passed?", "--default", "wait for it"];
        let calls: [(&[&str], &str); 7] = [
            (&[], "--class"),
            (&["--class", "policy"], "--class-basis"),
            (&["--class-basis", "it is policy"], "--class"),
            (&["--class", "", "--class-basis", "it is policy"], "--class"),
            (
                &["--class", "policy", "--class-basis", " "],
                "--class-basis",
            ),
            (&["--class", "policy", "--class-basis"], "--class-basis"),
            (&["--class", "--class-basis", "it is policy"], "--class"),
        ];
        for (extra, missing) in calls {
            // The client appends --actor after the caller's own arguments.
            let args: Vec<String> = base
                .iter()
                .chain(extra)
                .chain(&["--actor", "builder"])
                .map(|a| a.to_string())
                .collect();
            let (code, out) = super::cmd_blocked("sp-x", &args);
            assert_eq!(code, super::CANNOT_TELL, "{extra:?}: {out}");
            assert!(
                out.contains(&format!("{missing} is required;"))
                    && out.ends_with(super::BLOCKED_USAGE),
                "{extra:?}: {out}"
            );
        }
    }

    #[test_id(t1qwwiy)]
    #[test]
    fn a_blocked_ask_to_the_operator_states_what_was_read_or_is_not_sent() {
        let dir = testkit::TempDir::new("blocked-what-was-read");
        let sent = dir.path().join("sent");
        let mail = dir.path().join("mail");
        testkit::write_exe(&mail, &format!("#!/bin/sh\ncat > '{}'\n", sent.display()));
        let _env = testkit::env(&[("SPIRA_MAIL_SH", Some(&mail.to_string_lossy()))]);
        let blocked = |extra: &[&str]| {
            let args: Vec<String> = [
                "Has the Control run passed?",
                "--default",
                "wait for it",
                "--class",
                "policy",
                "--class-basis",
                "it is policy",
            ]
            .iter()
            .chain(extra)
            .chain(&["--actor", "builder"])
            .map(|a| a.to_string())
            .collect();
            super::cmd_blocked("sp-x", &args)
        };
        for extra in [&[][..], &["--read", " "], &["--read"]] {
            let (code, out) = blocked(extra);
            assert_eq!(code, super::CANNOT_TELL, "{extra:?}: {out}");
            assert!(
                out.contains("--read is required;") && out.ends_with(super::BLOCKED_USAGE),
                "{extra:?}: {out}"
            );
            assert!(!sent.exists(), "{extra:?}");
        }
        blocked(&["--read", "the round design covers reds, not this"]);
        let body = std::fs::read_to_string(&sent).unwrap();
        assert!(
            body.contains("## What was read\nthe round design covers reds, not this\n"),
            "{body}"
        );
    }

    #[test_id(tphowxs)]
    #[test]
    fn a_blocked_call_to_the_concierge_with_a_class_or_an_unknown_recipient_sends_nothing() {
        let dir = testkit::TempDir::new("blocked-concierge-refused");
        let sent = dir.path().join("sent");
        let mail = dir.path().join("mail");
        testkit::write_exe(
            &mail,
            &format!("#!/bin/sh\necho \"$@\" > '{}'\n", sent.display()),
        );
        let _env = testkit::env(&[("SPIRA_MAIL_SH", Some(&mail.to_string_lossy()))]);
        let calls: [&[&str]; 7] = [
            &["--to", "concierge", "--read", "the statutes"],
            &[
                "--to",
                "concierge",
                "--class",
                "policy",
                "--class-basis",
                "it is policy",
            ],
            &["--to", "concierge", "--class", "policy"],
            &["--to", "concierge", "--class-basis", "it is policy"],
            &["--to", "concierge", "--class"],
            &["--to", "elsewhere"],
            &["--to"],
        ];
        for extra in calls {
            let args: Vec<String> = ["Dispatch the run?", "--default", "wait"]
                .iter()
                .chain(extra)
                .chain(&["--actor", "builder"])
                .map(|a| a.to_string())
                .collect();
            let (code, out) = super::cmd_blocked("sp-x", &args);
            assert_eq!(code, super::CANNOT_TELL, "{extra:?}: {out}");
            assert!(out.ends_with(super::BLOCKED_USAGE), "{extra:?}: {out}");
            assert!(!sent.exists(), "{extra:?}");
        }
    }

    #[test_id(tj4gi7f)]
    #[test]
    fn a_flag_is_never_taken_as_a_successor() {
        for bad in ["--help", "-h", "--", ""] {
            assert!(!is_bead_id("sp", bad), "{bad:?}");
        }
    }

    use super::*;

    #[test_id(theaybd)]
    #[test]
    fn a_content_write_recorded_by_the_previous_release_is_answered_and_runs_nothing() {
        let argv = ["content-write", "", "gate", "discover", "--branch", "b"]
            .map(String::from)
            .to_vec();
        let row = crate::control::work_requests::WorkRequest {
            id: "wr-1".into(),
            bead: "-".into(),
            actor: "content".into(),
            argv,
            stdin: None,
            bound_ms: 1,
            wait_ms: 0,
            state: "running".into(),
            code: None,
            output: String::new(),
            truncated: false,
            queued_at: 0,
            started_at: None,
            finished_at: None,
            ask: None,
            answer: None,
        };
        let (code, out) = super::run_recorded(&row);
        assert_eq!(code, crate::CANNOT_TELL, "{out}");
        assert!(out.contains("unknown verb \"gate\""), "{out}");
    }

    fn commit(sha: &str, message: &str) -> (String, String, String) {
        (
            sha.into(),
            message.lines().next().unwrap_or("").into(),
            message.into(),
        )
    }

    #[test_id(t6xza0e)]
    #[test]
    fn a_commit_naming_a_bead_not_in_flight_still_refuses() {
        let commits = [
            commit("aaa1", "sp-gone: a dropped bead's change\n"),
            commit("bbb2", "sp-own: my change\n"),
        ];
        let in_flight = |id: &str| id == "sp-sib";
        let refused = unnamed_commits(&commits, "sp-own", &in_flight);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(
            refused[0].contains("aaa1") && refused[0].contains("sp-gone"),
            "{refused:?}"
        );
    }

    #[test_id(ti44hol)]
    #[test]
    fn a_commit_naming_no_bead_still_refuses() {
        let commits = [
            commit("ccc3", "fix the thing\n"),
            commit("bbb2", "sp-own: my change\n"),
        ];
        let in_flight = |_: &str| true;
        let refused = unnamed_commits(&commits, "sp-own", &in_flight);
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert!(refused[0].contains("ccc3"), "{refused:?}");
    }

    fn pair(sha: &str, message: &str) -> (String, String) {
        (sha.into(), message.into())
    }

    fn fake_store(
        held: &'static [&'static str],
    ) -> impl FnMut(&[String]) -> Result<Vec<String>, String> {
        move |ids| {
            Ok(ids
                .iter()
                .filter(|i| held.contains(&i.as_str()))
                .cloned()
                .collect())
        }
    }

    #[test_id(tq7r8iz)]
    #[test]
    fn fixture_ids_in_a_commit_body_do_not_refuse_submit() {
        let commits = [pair("aaa1bbb2ccc3", "sp-own: x\n\nanswers sp-a and sp-b\n")];
        assert_eq!(
            phantom_refusal(&commits, "sp", &mut fake_store(&["sp-own"])),
            None
        );
    }

    #[test_id(tn225xn)]
    #[test]
    fn a_well_formed_id_the_store_lacks_refuses_submit_naming_the_commit() {
        let commits = [pair("aaa1bbb2ccc3", "sp-own: x\n\nsee sp-zzzzzz\n")];
        let (code, text) = phantom_refusal(&commits, "sp", &mut fake_store(&["sp-own"])).unwrap();
        assert_eq!(code, REFUSED);
        assert!(
            text.contains("aaa1bbb2c") && text.contains("sp-zzzzzz") && text.contains("Reword"),
            "{text}"
        );
    }

    #[test_id(tff0i7a)]
    #[test]
    fn a_store_that_cannot_answer_the_citation_check_is_cannot_tell() {
        let commits = [pair("aaa1", "sp-own: see sp-zzzzzz\n")];
        let (code, text) = phantom_refusal(&commits, "sp", &mut |_| Err("down".into())).unwrap();
        assert_eq!(code, CANNOT_TELL);
        assert!(text.contains("did not answer the citation check"), "{text}");
    }

    #[test_id(tnlz0ou)]
    #[test]
    fn a_sibling_named_with_trailing_punctuation_or_as_a_child_submits() {
        let commits = [
            commit("aaa1", "fix for sp-sib.\n"),
            commit("ddd4", "sp-sib.1: the child\n"),
        ];
        let in_flight = |id: &str| id == "sp-sib" || id == "sp-sib.1";
        assert!(unnamed_commits(&commits, "sp-own", &in_flight).is_empty());
    }

    #[test_id(t4k3bum)]
    #[test]
    fn a_sibling_id_is_named_whole_not_as_a_prefix() {
        let commits = [commit("aaa1", "sp-sib2: a longer id\n")];
        let in_flight = |id: &str| id == "sp-sib";
        assert_eq!(unnamed_commits(&commits, "sp-own", &in_flight).len(), 1);
    }

    #[test_id(tw2hnjg)]
    #[test]
    fn a_tip_behind_the_landing_ref_submits() {
        let commits = [commit("bbb2", "sp-own: my change\n")];
        let in_flight = |_: &str| false;
        assert_eq!(
            finishing_refusal(
                "local/main",
                "tip1",
                "sp-own",
                Some("fork1"),
                &commits,
                &in_flight
            ),
            None
        );
    }

    fn no_fetch(_: &str, _: &str) -> (i32, String) {
        panic!("fetched");
    }

    #[test_id(tkkzh64)]
    #[test]
    fn a_tip_that_conflicts_with_the_landing_ref_is_refused_naming_the_paths() {
        let out = "t\nCONFLICT (content): Merge conflict in a/one.rs\nCONFLICT (content): Merge conflict in b/two.rs\n";
        let (code, msg) = merge_refusal(
            &|_| (1, out.to_string()),
            &no_fetch,
            None,
            "sp",
            "local/main",
            "local/main",
            "tip1",
        )
        .expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("a/one.rs, b/two.rs")
                && msg.contains("local/main")
                && msg.contains("work submit"),
            "{msg}"
        );
    }

    #[test_id(tgf1hkb)]
    #[test]
    fn a_tip_behind_the_landing_ref_that_merges_cleanly_submits() {
        assert_eq!(
            merge_refusal(
                &|_| (0, "tree\n".to_string()),
                &no_fetch,
                None,
                "sp",
                "local/main",
                "local/main",
                "tip1"
            ),
            None
        );
    }

    #[test_id(t9yosdd)]
    #[test]
    fn a_merge_check_that_cannot_run_cannot_tell() {
        let (code, msg) = merge_refusal(
            &|_| (128, "fatal: x\n\n".to_string()),
            &no_fetch,
            None,
            "sp",
            "local/main",
            "base",
            "tip1",
        )
        .expect("refused");
        assert_eq!(code, CANNOT_TELL);
        assert!(msg.contains("onto base failed: fatal: x"), "{msg}");
    }

    fn conflict_git<'a>(
        log: (i32, &'static str),
        calls: &'a std::cell::RefCell<Vec<Vec<String>>>,
    ) -> impl Fn(&[&str]) -> (i32, String) + 'a {
        move |a: &[&str]| {
            calls
                .borrow_mut()
                .push(a.iter().map(|s| s.to_string()).collect());
            if a.contains(&"merge-tree") {
                (
                    1,
                    "t\nCONFLICT (content): Merge conflict in a/one.rs\n".to_string(),
                )
            } else {
                (log.0, log.1.to_string())
            }
        }
    }

    #[test_id(ty6k8ox)]
    #[test]
    fn a_conflicting_tip_names_the_landed_beads() {
        let calls = std::cell::RefCell::new(Vec::new());
        let git = conflict_git(
            (0, "aaa\tspira: land sp-pz98pw — x\nbbb\tsp-pz98pw: y\n"),
            &calls,
        );
        let (code, msg) = merge_refusal(&git, &no_fetch, None, "sp", "local/main", "base", "tip1")
            .expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("a/one.rs") && msg.contains("work test") && msg.contains("work submit"),
            "{msg}"
        );
        assert_eq!(msg.matches("sp-pz98pw").count(), 1, "{msg}");
        let log = calls
            .borrow()
            .iter()
            .find(|c| c.contains(&"log".to_string()))
            .cloned()
            .expect("log called");
        assert!(log.contains(&"tip1..base".to_string()), "{log:?}");
        assert!(
            log.ends_with(&["--".to_string(), "a/one.rs".to_string()]),
            "{log:?}"
        );
    }

    #[test_id(tem24jh)]
    #[test]
    fn a_log_that_cannot_be_read_still_refuses() {
        let calls = std::cell::RefCell::new(Vec::new());
        let git = conflict_git((128, "fatal: x\n"), &calls);
        let (code, msg) = merge_refusal(&git, &no_fetch, None, "sp", "local/main", "base", "tip1")
            .expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("landed since your branch forked: unknown"),
            "{msg}"
        );
    }

    #[test_id(tyqad8v)]
    #[test]
    fn a_clean_tip_runs_only_the_trial_merge() {
        let calls = std::cell::RefCell::new(Vec::<Vec<String>>::new());
        let git = |a: &[&str]| {
            calls
                .borrow_mut()
                .push(a.iter().map(|s| s.to_string()).collect());
            (0, "tree\n".to_string())
        };
        assert_eq!(
            merge_refusal(&git, &no_fetch, None, "sp", "local/main", "base", "tip1"),
            None
        );
        let calls = calls.borrow();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].contains(&"merge-tree".to_string()), "{calls:?}");
    }

    #[test_id(tqop60i)]
    #[test]
    fn changed_paths_shows_thirty_of_thirty_one_and_keeps_the_total() {
        let all: Vec<String> = (0..31).map(|i| format!("f{i}.rs")).collect();
        let ChangedPaths::Paths { shown, total } = capped(all) else {
            panic!("not paths")
        };
        assert_eq!((shown.len(), total), (30, 31));
    }

    #[test_id(tfqbk4n)]
    #[test]
    fn a_remote_landing_ref_is_fetched_before_the_trial_merge() {
        let order = std::cell::RefCell::new(Vec::<String>::new());
        let fetch = |r: &str, b: &str| {
            order.borrow_mut().push(format!("fetch {r} {b}"));
            (0, String::new())
        };
        let git = |a: &[&str]| {
            if a.contains(&"merge-tree") {
                order.borrow_mut().push("merge-tree".to_string());
            }
            (0, "tree\n".to_string())
        };
        assert_eq!(
            merge_refusal(
                &git,
                &fetch,
                Some("origin"),
                "sp",
                "origin/main",
                "refs/remotes/origin/main",
                "tip1"
            ),
            None
        );
        assert_eq!(*order.borrow(), ["fetch origin main", "merge-tree"]);
    }

    #[test_id(ttlvir9)]
    #[test]
    fn a_failed_fetch_cannot_tell_and_skips_the_trial_merge() {
        let git = |_: &[&str]| -> (i32, String) { panic!("merge-tree called") };
        let fetch = |_: &str, _: &str| (128, "fatal: unable to access\n".to_string());
        let (code, msg) = merge_refusal(
            &git,
            &fetch,
            Some("origin"),
            "sp",
            "origin/main",
            "origin/main",
            "tip1",
        )
        .expect("refused");
        assert_eq!(code, CANNOT_TELL);
        assert!(
            msg.contains("could not fetch origin main") && msg.contains("unable to access"),
            "{msg}"
        );
    }

    #[test_id(txxmegl)]
    #[test]
    fn a_local_landing_ref_is_not_fetched() {
        assert_eq!(
            merge_refusal(
                &|_| (0, "tree\n".to_string()),
                &no_fetch,
                None,
                "sp",
                "local/main",
                "local/main",
                "tip1"
            ),
            None
        );
    }

    const TREE: &str = "0123456789abcdef0123456789abcdef01234567";

    enum Shape {
        Conflict,
        Contained,
        Merge,
        Disjoint,
        GitDown,
    }

    fn pair_git(shape: Shape) -> impl Fn(&[&str]) -> (i32, String) {
        move |a: &[&str]| {
            let has = |w: &str| a.contains(&w);
            match (&shape, a.first().copied()) {
                (Shape::GitDown, _) => (128, "fatal: broken repository\n".into()),
                (_, Some("merge-base")) if has("--is-ancestor") => (
                    if matches!(shape, Shape::Contained) {
                        0
                    } else {
                        1
                    },
                    String::new(),
                ),
                (_, Some("merge-base")) => (0, "fork\n".into()),
                (_, Some("diff")) => (
                    0,
                    if a.last() == Some(&"tip2") && matches!(shape, Shape::Disjoint) {
                        "b.rs\n"
                    } else {
                        "a.rs\n"
                    }
                    .into(),
                ),
                (_, _) if has("commit-tree") => (0, "pairc\n".into()),
                (Shape::Conflict, _) if has("merge-tree") && has("pairc") => (
                    1,
                    format!("{TREE}\n\nCONFLICT (content): Merge conflict in a.rs\n"),
                ),
                _ => (0, format!("{TREE}\n")),
            }
        }
    }

    fn waiting(id: &str, state: &str, tip: &str) -> serde_json::Value {
        serde_json::json!({"bead_id": id, "state": state, "tip": tip})
    }

    #[test_id(t0hhsw8)]
    #[test]
    fn a_conflicting_waiting_row_is_named_with_its_state_and_paths() {
        let rows = [waiting("sp-other", "CERTIFIED", "tip2")];
        let text = pair_advice(
            &pair_git(Shape::Conflict),
            &rows,
            "base",
            "tip1",
            "sp-own",
            &[],
        );
        assert!(
            text.contains("sp-other") && text.contains("CERTIFIED") && text.contains("a.rs"),
            "{text}"
        );
        assert!(
            text.contains("advice") && !text.contains("compared)"),
            "{text}"
        );
    }

    #[test_id(tpavq96)]
    #[test]
    fn a_contained_waiting_row_is_named_as_contained_and_a_container_as_containing() {
        let rows = [waiting("sp-other", "SUBMITTED", "tip2")];
        let text = pair_advice(
            &pair_git(Shape::Contained),
            &rows,
            "base",
            "tip1",
            "sp-own",
            &[],
        );
        assert!(
            text.contains("sp-other (SUBMITTED) contains this branch"),
            "{text}"
        );
    }

    #[test_id(tb44jo4)]
    #[test]
    fn merging_and_disjoint_rows_give_only_the_compared_count() {
        let rows = [
            waiting("sp-m", "SUBMITTED", "tip2"),
            waiting("sp-own", "SUBMITTED", "tip1"),
            waiting("sp-pre", "CERTIFIED", "tip3"),
            waiting("sp-w", "WORKING", "tip4"),
            waiting("sp-n", "SUBMITTED", ""),
        ];
        for shape in [Shape::Merge, Shape::Disjoint] {
            let text = pair_advice(
                &pair_git(shape),
                &rows,
                "base",
                "tip1",
                "sp-own",
                &["sp-pre".to_string()],
            );
            assert!(
                text.contains("no waiting item's branch conflicts with this one (1 compared)"),
                "{text}"
            );
        }
    }

    #[test_id(t6fn5ru)]
    #[test]
    fn a_failing_git_call_gives_the_error_and_never_the_none_line() {
        let rows = [waiting("sp-other", "SUBMITTED", "tip2")];
        let text = pair_advice(
            &pair_git(Shape::GitDown),
            &rows,
            "base",
            "tip1",
            "sp-own",
            &[],
        );
        assert!(
            text.contains("sp-other") && text.contains("broken repository"),
            "{text}"
        );
        assert!(!text.contains("compared)"), "{text}");
    }

    #[test_id(tq1wvk3)]
    #[test]
    fn a_submit_beside_a_conflicting_waiting_row_exits_zero_names_it_and_moves_the_row() {
        use crate::control::store::Store;
        use lifecycle::bead::{BeadState, Stack};
        use runtime::ports::VirtualClock;
        use state_store::{Config, Contract, MemBackend, Ports, Request};
        let store = Store::new(
            Contract::open(
                MemBackend::new(),
                Ports::virtual_clock(&VirtualClock::new(0)),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap(),
            1_000,
        );
        let plane = crate::plane::Plane(&store);
        let (own, other, own_tip, other_tip) = (
            "sp-own111",
            "sp-other22",
            "1111111111111111111111111111111111111111",
            "2222222222222222222222222222222222222222",
        );
        for (id, tip) in [(own, own_tip), (other, other_tip)] {
            assert!(!store
                .create(
                    id,
                    Some("harness"),
                    None,
                    100,
                    &Request::new(&format!("c-{id}"), "test", "t")
                )
                .unwrap());
            let claim = BeadEventKind::Claim {
                holder: "dwarf-1".into(),
                lease_until: crate::db::now_epoch() + 3_600,
                stack: Stack::new(),
                stack_depth: 0,
                stack_max_depth: 4,
                persona: None,
                directed: None,
                account: None,
                launch: None,
            };
            assert_eq!(plane.apply(id, "dwarf-1", &claim).0, 0);
            if id == other {
                assert_eq!(
                    plane
                        .apply(id, "dwarf-1", &BeadEventKind::Submit { tip: tip.into() })
                        .0,
                    0
                );
            }
        }
        let done = plane.apply(
            own,
            "dwarf-1",
            &BeadEventKind::Submit {
                tip: own_tip.into(),
            },
        );
        let git = pair_git(Shape::Conflict);
        let (code, answer) = with_pair_advice(done, || {
            waiting_pair_advice(
                &|a| plane.read(a),
                &git,
                "harness",
                "base",
                own_tip,
                own,
                &[],
            )
        });
        assert_eq!(code, 0, "{answer}");
        assert!(
            answer.contains(other) && answer.contains("a.rs"),
            "{answer}"
        );
        let row = plane.bead(own).unwrap().unwrap();
        assert_eq!(
            (row.state, row.tip.as_deref()),
            (BeadState::Submitted, Some(own_tip))
        );
    }

    #[test_id(t4nz7hd)]
    #[test]
    fn advice_never_changes_a_refused_or_failed_submit() {
        assert_eq!(
            with_pair_advice((REFUSED, "refused".into()), || panic!(
                "no advice on a refusal"
            )),
            (REFUSED, "refused".into())
        );
    }

    #[test_id(tc66zy2)]
    #[test]
    fn a_tip_sharing_no_history_with_the_landing_ref_refuses() {
        let in_flight = |_: &str| false;
        let refused = finishing_refusal("local/main", "tip1", "sp-own", None, &[], &in_flight)
            .expect("refused");
        assert!(refused.contains("shares no history"), "{refused}");
    }

    #[test_id(tdcpzx4)]
    #[test]
    fn done_on_a_dropped_or_done_bead_is_a_no_op_for_every_actor() {
        for st in [bead::BeadState::Dropped, bead::BeadState::Done] {
            let (code, msg) = already_finished_noop("sp-x", st).unwrap();
            assert_eq!(code, 0);
            assert_eq!(
                msg,
                format!("sp-x is already {}; nothing to do", st.as_str())
            );
        }
        assert!(already_finished_noop("sp-x", bead::BeadState::Working).is_none());
        assert!(already_finished_noop("sp-x", bead::BeadState::Landed).is_none());
    }

    #[test_id(tyhfs6l)]
    #[test]
    fn a_skuld_draft_with_prose_on_its_depends_line_is_refused_at_done() {
        let prose = "### Draft: Fix it\n\nDepends: none. Related: sp-7gyqqy (rollback) and sp-0khlo0 (hotfix). Both touch `activate.rs`; sequence them, do not merge them.\n";
        let (code, msg) = skuld_draft_notes_refusal("sp-r", &of(prose)).expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("Fix it") && msg.contains("work note") && msg.contains("Context"),
            "{msg}"
        );
        assert!(skuld_draft_notes_refusal(
            "sp-r",
            &of("### Draft: Fix it\n\nDepends: sp-a, draft 1\n")
        )
        .is_none());
    }

    #[test_id(tgqxx3b)]
    #[test]
    fn a_skuld_draft_referencing_other_work_is_accepted_at_done_in_each_form() {
        for line in [
            "github:o/r#7",
            "sp-req",
            r#"github:o/r#7 "Add \"x\", and y""#,
            r#"sp-req "T", sp-a, draft 1"#,
        ] {
            let notes = of(&format!("### Draft: Fix it\n\nDepends: {line}\n"));
            assert_eq!(skuld_draft_notes_refusal("sp-r", &notes), None, "{line}");
        }
    }

    #[test_id(tvgke5b)]
    #[test]
    fn a_reference_on_a_draft_that_becomes_a_follow_ups_body_is_refused_at_done() {
        struct Empty;
        impl drafts::depends::Store for Empty {
            fn redrafts(&self, _: &str) -> Result<Vec<drafts::depends::Link>, String> {
                Ok(vec![])
            }
            fn carrying(&self, _: &str) -> Result<Vec<String>, String> {
                Ok(vec![])
            }
            fn row(&self, _: &str) -> Result<Option<drafts::depends::Row>, String> {
                Ok(None)
            }
        }
        let notes = of("### Draft: Fix x\n\nDepends: github:o/r#7\n");
        assert_eq!(skuld_depends_refusal("sp-r", &notes, &[], &Empty), None);
        let (code, msg) = skuld_depends_refusal("sp-r", &notes, &deps(), &Empty).expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("github:o/r#7") && msg.contains("not filed as a new item"),
            "{msg}"
        );
    }

    #[test_id(tag9ozr)]
    #[test]
    fn a_skuld_draft_that_deletes_an_alarm_without_a_retires_line_is_refused_at_done() {
        let draft = |build: &str| {
            format!(
                "### Draft: Drop it\n\n## Outcome\nx\n\n## Build\n{build}\nOpen: q; default: d\n"
            )
        };
        let (code, msg) =
            skuld_draft_notes_refusal("sp-r", &of(&draft("Delete the alarm for stalls.")))
                .expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("Drop it") && msg.contains("Retires: none"),
            "{msg}"
        );
        for ok in [
            "Retires: none\nRemove the alarm's unused field",
            "Delete the alarm.\nRetires: the alarm; replaced by sp-new",
            "Add the alarm.",
        ] {
            assert_eq!(
                skuld_draft_notes_refusal("sp-r", &of(&draft(ok))),
                None,
                "{ok}"
            );
        }
        let two = "### Draft: First\n\n## Build\nRetires: the alarm; replaced by draft 2\nOpen: q; default: d\n### Draft: Second\n\n## Build\nAdd it.\nOpen: q; default: d\n".to_string();
        assert_eq!(skuld_draft_notes_refusal("sp-r", &of(&two)), None);
        let missing = two.replace("draft 2", "draft 3");
        assert!(skuld_draft_notes_refusal("sp-r", &of(&missing)).is_some());
    }

    #[test_id(t8lhrc6)]
    #[test]
    fn a_skuld_draft_with_a_paragraph_after_its_open_line_is_refused_at_done() {
        let notes = "### Draft: First\n\nbody\nOpen: q; default: d\nCorrection to \"First\": twelve, not eleven.\n### Draft: Second\n\nbody2\n";
        let (code, msg) = skuld_draft_notes_refusal("sp-r", &of(notes)).expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("draft \"First\"")
                && msg.contains("Correction to")
                && msg.contains("work done"),
            "{msg}"
        );
        assert!(!msg.contains("Second"), "{msg}");
    }

    #[test_id(t9tuvqx)]
    #[test]
    fn an_information_note_after_a_draft_closes_at_done_and_prose_is_still_refused() {
        let draft = "### Draft: T\n\nbody\nOpen: q; default: d";
        let info = "### Request notes: x\n\nrow a\nrow b";
        let corrected = draft.replace("body", "corrected");
        let book = drafts::notes::Notebook::session(&[&format!("{draft}\n"), info, &corrected]);
        assert!(book.notes.ends_with(info), "{}", book.notes);
        assert_eq!(skuld_draft_notes_refusal("sp-r", &book.read()), None);
        let (code, msg) = skuld_draft_notes_refusal(
            "sp-r",
            &of(&format!("{draft}\nCorrection: twelve, not eleven.\n")),
        )
        .expect("refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("after its Open: line comes `Correction: twelve, not eleven.`")
                && msg.contains("Resend the whole draft")
                && msg.contains("### <name>"),
            "{msg}"
        );
    }

    #[test_id(tn2wq8d)]
    #[test]
    fn a_resent_skuld_draft_followed_by_a_no_progress_note_closes_at_done() {
        let draft = "### Draft: T\n\nbody\nOpen: q\n";
        let mut book = drafts::notes::Notebook::session(&[draft]);
        book.write("bead.sh", "Concierge: a note")
            .write(drafts::notes::SESSION, draft)
            .write("dwarf", "No progress (no-commit): nothing moved\n\nHeld for 30m (no-progress streak 2, branch stuck at abc) — not re-claimed until 2026-11-24T10:00:00Z. No attempt charged.\n");
        assert_eq!(skuld_draft_notes_refusal("sp-r", &book.read()), None);
    }

    #[test_id(td6fwh4)]
    #[test]
    fn a_working_exit_the_rune_does_not_declare_is_refused_by_name() {
        let exits = v(&["DONE", "ask", "park", "hold"]);
        let (code, msg) = working_exit_check("submit", "SUBMITTED", "spike", &exits).unwrap();
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("spike")
                && msg.contains("SUBMITTED")
                && msg.contains("DONE ask park hold"),
            "{msg}"
        );
        assert!(working_exit_check("done", "DONE", "spike", &exits).is_none());
        assert!(
            working_exit_check("submit", "SUBMITTED", "builder", &v(&["SUBMITTED", "ask"]))
                .is_none()
        );
    }

    #[test_id(tfq5imr)]
    #[test]
    fn a_refused_working_exit_names_the_next_step_the_rune_does_declare() {
        let refusal = |verb: &str, exit: &str, rune: &str, exits: &[&str]| {
            working_exit_check(verb, exit, rune, &v(exits)).unwrap().1
        };
        let builder = refusal(
            "done",
            "DONE",
            "builder",
            &["SUBMITTED", "ask", "park", "hold"],
        );
        assert!(
            builder.contains("run `work submit`")
                && builder.contains("ask with `work blocked` that this bead be closed"),
            "{builder}"
        );
        let spike = refusal(
            "submit",
            "SUBMITTED",
            "spike",
            &["DONE", "ask", "park", "hold"],
        );
        assert!(
            spike.contains("close it with `work done --delivers"),
            "{spike}"
        );
        for (verb, exit) in [("done", "DONE"), ("submit", "SUBMITTED")] {
            let neither = refusal(verb, exit, "asker", &["ask", "hold"]);
            assert!(neither.ends_with("ask with `work blocked`"), "{neither}");
        }
    }

    #[test_id(t8nwxnz)]
    #[test]
    fn submit_from_ready_is_refused_naming_the_state_and_the_way_out() {
        let tip = "a".repeat(40);
        let mut row = bead::LifecycleRow::filed("sp-x");
        row.state = bead::BeadState::Ready;
        let (code, msg) = submit_state_refusal(&row, &tip).expect("a READY submit is refused");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("sp-x is READY, not WORKING") && msg.contains("claim it first"),
            "{msg}"
        );
        row.state = bead::BeadState::Rework;
        let (_, msg) = submit_state_refusal(&row, &tip).unwrap();
        assert!(
            msg.contains("REWORK") && msg.contains("claim it first"),
            "{msg}"
        );
        row.state = bead::BeadState::Landed;
        let (_, msg) = submit_state_refusal(&row, &tip).unwrap();
        assert!(
            msg.contains("LANDED") && !msg.contains("claim it first"),
            "{msg}"
        );
        for legal in [
            bead::BeadState::Working,
            bead::BeadState::Submitted,
            bead::BeadState::Certified,
        ] {
            row.state = legal;
            assert!(submit_state_refusal(&row, &tip).is_none(), "{legal:?}");
        }
    }

    fn working_row(persona: &str) -> bead::LifecycleRow {
        let mut row = bead::LifecycleRow::filed("sp-x");
        row.state = bead::BeadState::Working;
        row.persona = Some(persona.to_string());
        row
    }

    #[test_id(tvnuzh1)]
    #[test]
    fn a_return_whose_only_cause_was_a_send_back_is_admitted_at_its_tip_and_a_red_tip_is_not() {
        let tip = "abc";
        let mut row = working_row("builder");
        assert_eq!(
            super::submit_preflight("sp-x", &row, tip, "builder", false),
            None,
            "no red recorded at the tip: the send-back was the only cause"
        );
        row.ejected_red_tip = Some(tip.to_string());
        let (code, _) = super::submit_preflight("sp-x", &row, tip, "builder", false).unwrap();
        assert_eq!(code, REFUSED);
        row.ejected_red_tip = Some("another".to_string());
        assert_eq!(
            super::submit_preflight("sp-x", &row, tip, "builder", false),
            None,
            "a red at an older tip does not stop a resubmit of this one"
        );
    }

    #[test_id(t99l63s)]
    #[test]
    fn the_shipped_runes_send_a_spike_to_done_and_a_builder_to_submitted() {
        let runes = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("runes");
        let go = |persona: &str, verb: &str, exit: &str| {
            working_exit_refusal_in(&runes, verb, exit, &working_row(persona), persona)
        };
        let (code, msg) = go("spike", "submit", "SUBMITTED").unwrap();
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("spike")
                && msg.contains("SUBMITTED")
                && msg.contains("DONE ask park hold"),
            "{msg}"
        );
        assert!(go("spike", "done", "DONE").is_none());
        assert!(go("builder", "submit", "SUBMITTED").is_none());
        assert!(go("builder", "done", "DONE").is_some());
        let mut submitted = working_row("spike");
        submitted.state = bead::BeadState::Submitted;
        assert!(
            working_exit_refusal_in(&runes, "submit", "SUBMITTED", &submitted, "spike").is_none()
        );
    }

    fn v(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|x| x.to_string()).collect()
    }

    fn call(xs: &[&str], actor: &str) -> Call {
        split_reserved(&[v(xs), v(&["--actor", actor])].concat())
    }

    fn tool(program: &'static str, args: &[&str]) -> Step {
        Step::Tool {
            program,
            args: v(args),
            stdin: None,
        }
    }

    // ---- a refutation of a send-back ----

    fn refuting(text: &str) -> Vec<String> {
        v(&["--refutes", "tnew0001:3", "--stdin", text])
    }

    #[test_id(tv4q1ft)]
    #[test]
    fn a_refutation_is_kept_for_the_pass_noted_on_the_item_and_counted_once() {
        let run = testkit::TempDir::new("submit-refutation");
        let notes = std::cell::RefCell::new(Vec::new());
        let counted = std::cell::Cell::new(0);
        super::record_refutation(
            Some(run.path()),
            "sp-a",
            "abc",
            &refuting("the clock is a parameter"),
            &|t| {
                notes.borrow_mut().push(t.to_string());
                Ok(())
            },
            &|| counted.set(counted.get() + 1),
        )
        .unwrap();
        let kept = spira_config::test_review_ledger::refutation(run.path(), "sp-a").unwrap();
        assert_eq!(
            (kept.test_id.as_str(), kept.question, kept.tip.as_str()),
            ("tnew0001", 3, "abc")
        );
        assert_eq!(kept.text, "the clock is a parameter");
        assert_eq!(counted.get(), 1);
        assert!(notes.borrow()[0].contains("the clock is a parameter"));
    }

    #[test_id(t0lw5tl)]
    #[test]
    fn a_submit_with_no_refutation_clears_one_an_earlier_submit_left() {
        let run = testkit::TempDir::new("submit-refutation-clear");
        super::record_refutation(
            Some(run.path()),
            "sp-a",
            "abc",
            &refuting("x"),
            &|_| Ok(()),
            &|| {},
        )
        .unwrap();
        super::record_refutation(Some(run.path()), "sp-a", "def", &[], &|_| Ok(()), &|| {
            panic!("nothing to count")
        })
        .unwrap();
        assert_eq!(
            spira_config::test_review_ledger::refutation(run.path(), "sp-a"),
            None
        );
    }

    #[test_id(tfb252e)]
    #[test]
    fn a_refutation_without_a_send_back_named_or_without_text_is_refused_and_keeps_nothing() {
        let run = testkit::TempDir::new("submit-refutation-bad");
        for args in [
            v(&["--refutes", "tnew0001", "--stdin", "x"]),
            v(&["--refutes", "tnew0001:9", "--stdin", "x"]),
            v(&["--refutes", "tnew0001:3"]),
            v(&["--refutes", "tnew0001:3", "--stdin", "  "]),
        ] {
            let got = super::record_refutation(
                Some(run.path()),
                "sp-a",
                "abc",
                &args,
                &|_| Ok(()),
                &|| panic!("counted"),
            );
            assert_eq!(got.unwrap_err().0, super::REFUSED, "{args:?}");
        }
        assert_eq!(
            spira_config::test_review_ledger::refutation(run.path(), "sp-a"),
            None
        );
    }

    #[test_id(t5jcvmi)]
    #[test]
    fn a_same_tip_resubmit_after_a_gate_fail_is_refused_because_the_gate_turned_red() {
        let gate = super::GateRedAt {
            step: Some("unit-tests".into()),
            message: None,
        };
        let said = super::red_tip_refusal("sp-a", "abc", None, Some(&gate));
        assert!(said.contains("the gate turned red"), "{said}");
    }

    // ---- the gate ----

    fn proof_dir(tag: &str) -> testkit::TempDir {
        testkit::TempDir::new(tag)
    }

    const TIP: &str = "3333333333333333333333333333333333333333";

    #[test_id(tuoi53k)]
    #[test]
    fn a_gate_red_tip_is_refused_saying_gate_with_the_step_and_message_and_a_round_eject_still_says_round(
    ) {
        let gate = super::GateRedAt {
            step: Some("fixture-config".into()),
            message: Some("SPIRA_X is not declared".into()),
        };
        let said = super::red_tip_refusal("sp-a", "abc", None, Some(&gate));
        assert!(
            said.contains("the gate")
                && said.contains("fixture-config")
                && said.contains("SPIRA_X is not declared")
                && !said.contains("round"),
            "{said}"
        );
        let round = super::red_tip_refusal("sp-a", "abc", Some("unit-tests"), Some(&gate));
        assert!(
            round.contains("a round ejected")
                && round.contains("unit-tests")
                && !round.contains("fixture-config"),
            "{round}"
        );
        assert!(super::red_tip_refusal("sp-a", "abc", None, None).contains("a round ejected"));
    }

    #[test_id(t7xsykf)]
    #[test]
    fn a_stored_gate_red_reads_back_its_step_and_message_and_a_stepless_one_still_reads_as_a_gate_red(
    ) {
        let row =
            serde_json::json!({"step": "fixture-config", "message": "SPIRA_X is not declared"});
        let got = super::gate_red_from(&row).unwrap();
        assert_eq!(
            (got.step.as_deref(), got.message.as_deref()),
            (Some("fixture-config"), Some("SPIRA_X is not declared"))
        );
        assert!(
            super::gate_red_from(&serde_json::json!({"step": "", "message": null}))
                .is_some_and(|g| g.step.is_none() && g.message.is_none())
        );
    }

    #[test_id(twxem95)]
    #[test]
    fn a_resubmit_without_a_passing_run_of_the_ejected_suite_is_refused_naming_it() {
        let dir = proof_dir("refuse");
        let run = dir.path().to_path_buf();
        spira_config::proof::record_failing(&run, "sp-a", &["test-x.sh".into()]).unwrap();
        let red = |_: &str, _: u64| (1, "test-x: 2 failed\n".to_string());
        let (code, msg) =
            proof_refusal(&run, "sp-a", TIP, &[], 60, &red).expect("a red run must not prove");
        assert_eq!(code, REFUSED);
        assert!(msg.contains("test-x.sh") && msg.contains("FAILED"), "{msg}");
        let broken = |_: &str, _: u64| (2, "no container".to_string());
        assert!(
            proof_refusal(&run, "sp-a", TIP, &[], 60, &broken).is_some(),
            "a check that could not run is unproven"
        );
    }

    #[test_id(to1yrlj)]
    #[test]
    fn a_resubmit_with_a_passing_run_at_the_new_tip_is_accepted_and_the_run_is_recorded() {
        let dir = proof_dir("accept");
        let run = dir.path().to_path_buf();
        spira_config::proof::record_failing(&run, "sp-a", &["test-x.sh".into()]).unwrap();
        let green = |c: &str, _: u64| (0, format!("{c}: 12 passed\n"));
        assert!(proof_refusal(&run, "sp-a", TIP, &[], 60, &green).is_none());
        let rec = std::fs::read_to_string(run.join("proof/sp-a/pass").join(TIP).join("test-x.sh"))
            .unwrap();
        assert_eq!(rec, "exit=0\nsummary=test-x.sh: 12 passed\n");
        let never = |_: &str, _: u64| -> (i32, String) { panic!("a proven check is not re-run") };
        assert!(proof_refusal(&run, "sp-a", TIP, &[], 60, &never).is_none());
        let other = "4444444444444444444444444444444444444444";
        assert!(
            proof_refusal(&run, "sp-a", other, &[], 60, &green).is_none(),
            "a new tip is proven afresh"
        );
    }

    #[test_id(t77h9i1)]
    #[test]
    fn a_diff_that_owes_a_tier_is_refused_until_it_passes_and_names_the_tier() {
        let dir = proof_dir("owed");
        let run = dir.path().to_path_buf();
        let owed = vec!["frontend".to_string()];
        let red = |_: &str, _: u64| (1, "svelte-check found 1 error\n".to_string());
        let (code, msg) = proof_refusal(&run, "sp-a", TIP, &owed, 60, &red)
            .expect("an unproven owed tier refuses");
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("frontend")
                && msg.contains("FAILED")
                && msg.contains("the runner that owns it"),
            "{msg}"
        );
        let green = |c: &str, _: u64| (0, format!("{c}: ok\n"));
        assert!(proof_refusal(&run, "sp-a", TIP, &owed, 60, &green).is_none());
        assert!(run
            .join("proof/sp-a/pass")
            .join(TIP)
            .join("frontend")
            .is_file());
    }

    #[test_id(th1cib1)]
    #[test]
    fn a_round_proven_check_is_never_run_in_band_and_does_not_refuse() {
        let dir = proof_dir("round-proven");
        let run = dir.path().to_path_buf();
        spira_config::proof::record_failing(&run, "sp-a", &["unit-tests".into()]).unwrap();
        let never =
            |_: &str, _: u64| -> (i32, String) { panic!("unit-tests is the round's to run") };
        assert!(
            proof_refusal(&run, "sp-a", TIP, &["unit-tests".to_string()], 60, &never).is_none()
        );
        for step in ["bare-suites", "image", "config-delta", "release-verify"] {
            spira_config::proof::record_failing(&run, "sp-a", &[step.into()]).unwrap();
            assert!(
                proof_refusal(&run, "sp-a", TIP, &[step.to_string()], 60, &never).is_none(),
                "{step}"
            );
        }
        let red = |_: &str, _: u64| (1, "test-x: 1 failed\n".to_string());
        spira_config::proof::record_failing(
            &run,
            "sp-a",
            &["unit-tests".into(), "test-x.sh".into()],
        )
        .unwrap();
        let (_, msg) = proof_refusal(&run, "sp-a", TIP, &[], 60, &red)
            .expect("a cheap check still proves in band");
        assert!(msg.contains("test-x.sh"), "{msg}");
    }

    #[test_id(t5jmu7q)]
    #[test]
    fn each_forced_check_is_run_by_the_runner_that_owns_it() {
        let ck = Some(("repo", "local/main"));
        let inv = |c: &str| check_invocation(c, TIP, "spira", ck).unwrap();
        assert_eq!(
            inv("test-x.sh"),
            ("testenv", v(&["--suites", "test-x.sh", TIP, "spira"]))
        );
        assert_eq!(inv("spira-lint"), ("testenv", v(&["lint", TIP, "spira"])));
        assert_eq!(
            inv("workspace-build"),
            ("testenv", v(&["lint", TIP, "spira"]))
        );
        assert_eq!(
            inv("fence-lifecycle-guard"),
            (
                "gate",
                v(&[
                    "fence-run",
                    "lifecycle-guard",
                    "--repo",
                    "repo",
                    "--tip",
                    TIP,
                    "--base",
                    "local/main"
                ])
            )
        );
        assert!(
            check_invocation("fence-lifecycle-guard", TIP, "spira", None).is_none(),
            "a fence with no checkout cannot be run, and is not handed to testenv"
        );
    }

    #[test_id(te4x4hs)]
    #[test]
    fn a_resubmit_after_an_eject_naming_a_fence_runs_the_fence_and_passes_when_it_passes() {
        let dir = proof_dir("fence");
        let run = dir.path().to_path_buf();
        spira_config::proof::record_failing(&run, "sp-a", &["fence-lifecycle-guard".into()])
            .unwrap();
        let ck = Some(("repo", "local/main"));
        let seen = std::cell::RefCell::new(Vec::new());
        let runner = |c: &str, _: u64| {
            let (program, args) = check_invocation(c, TIP, "spira", ck).unwrap();
            seen.borrow_mut().push((program, args));
            if program == "gate" {
                (0, "fence: lifecycle-guard checked 9 files\n".to_string())
            } else {
                (2, "batch: unknown suite\n".to_string())
            }
        };
        assert!(proof_refusal(&run, "sp-a", TIP, &[], 60, &runner).is_none());
        assert_eq!(seen.borrow().len(), 1);
        assert_eq!(seen.borrow()[0].0, "gate");
        assert!(spira_config::proof::proven(
            &run,
            "sp-a",
            TIP,
            "fence-lifecycle-guard"
        ));
    }

    #[test_id(tnt855t)]
    #[test]
    fn a_resubmit_after_an_eject_forcing_a_declared_tier_runs_that_tier_through_testenv_and_passes()
    {
        let dir = proof_dir("declared-tier");
        let run = dir.path().to_path_buf();
        spira_config::proof::record_failing(&run, "sp-a", &["gate".into()]).unwrap();
        let runner = |c: &str, _: u64| {
            let (program, args) = check_invocation(c, TIP, "remarkable-pipeline", None).unwrap();
            if (program, args.clone())
                == (
                    "testenv",
                    v(&["--suites", "gate", TIP, "remarkable-pipeline"]),
                )
            {
                (0, "gate: ok\n".to_string())
            } else {
                (2, "batch: unknown suite: testenv\n".to_string())
            }
        };
        assert!(proof_refusal(&run, "sp-a", TIP, &[], 60, &runner).is_none());
        assert!(spira_config::proof::proven(&run, "sp-a", TIP, "gate"));
    }

    #[test_id(t369sas)]
    #[test]
    fn a_diff_that_owes_nothing_runs_nothing() {
        let dir = proof_dir("owes-nothing");
        let run = dir.path().to_path_buf();
        let never = |_: &str, _: u64| -> (i32, String) {
            panic!("a backend-only diff owes no frontend run")
        };
        assert!(proof_refusal(&run, "sp-a", TIP, &[], 60, &never).is_none());
    }

    #[test_id(tczlsfb)]
    #[test]
    fn a_bead_with_no_named_checks_owes_no_proof() {
        let dir = proof_dir("none");
        let run = dir.path().to_path_buf();
        let never = |_: &str, _: u64| -> (i32, String) { panic!("nothing to run") };
        assert!(proof_refusal(&run, "sp-a", TIP, &[], 60, &never).is_none());
    }

    #[test_id(t4bcr1p)]
    #[test]
    fn a_steward_is_in_no_filing_row_and_every_filing_verb_refuses_it() {
        assert!(ALLOW
            .iter()
            .any(|(op, who)| *op == "verdict" && who.contains(&::bead::steward::RUNE)));
        assert!(ALLOW
            .iter()
            .any(|(op, who)| *op == "file" && !who.contains(&::bead::steward::RUNE)));
        for verb in ["file", "file-followup", "split"] {
            let (code, why) = gate(verb, &["--actor".into(), "steward".into()]).unwrap_err();
            assert_eq!(code, REFUSED, "{verb}");
            assert!(why.contains("a steward session cannot file"), "{why}");
        }
    }

    #[test_id(tvy5q6o)]
    #[test]
    fn the_session_door_admits_the_verbs_the_service_serves_and_no_others() {
        use spira_store::session_door as door;
        assert_eq!(door::BOUND_VERBS, BOUND_VERBS);
        assert_eq!(door::LANE_VERBS, LANE_VERBS);
    }

    #[test_id(tr1ciu7)]
    #[test]
    fn every_allow_row_names_a_known_verb() {
        for (op, who) in ALLOW {
            let verb = op.split(' ').next().unwrap();
            assert!(
                BOUND_VERBS.contains(&verb) || LANE_VERBS.contains(&verb),
                "{op}"
            );
            // The SOP verbs are kept, with no persona allowed them.
            assert!(!who.is_empty() || verb == "sop", "{op}");
        }
    }

    #[test_id(t57qmqd)]
    #[test]
    fn a_persona_may_not_run_a_verb_it_is_not_allowed() {
        let (code, msg) = permitted("groom close", Some("builder")).unwrap_err();
        assert_eq!(code, REFUSED);
        assert!(
            msg.contains("builder") && msg.contains("groom close"),
            "{msg}"
        );
        assert_eq!(
            gate("note-on", &v(&["sp-x1", "hi", "--actor", "builder"]))
                .unwrap_err()
                .0,
            REFUSED
        );
        assert_eq!(
            gate("queue", &v(&["eject", "sp-x1", "--actor", "groomer"]))
                .unwrap_err()
                .0,
            REFUSED
        );
    }

    #[test_id(t7je7io)]
    #[test]
    fn a_mender_asks_nobody_and_is_told_to_record_its_outcome() {
        let dir = testkit::TempDir::new("mender-never-asks");
        let sent = dir.path().join("sent");
        let mail = dir.path().join("mail");
        testkit::write_exe(&mail, &format!("#!/bin/sh\ncat >> '{}'\n", sent.display()));
        let _env = testkit::env(&[("SPIRA_MAIL_SH", Some(&mail.to_string_lossy()))]);
        let question = "Keep this mend?";
        let ask = [
            "ask",
            "--subject",
            question,
            "--kind",
            "question",
            "--default",
            "keep",
        ];
        let blocked = [
            "blocked",
            question,
            "--default",
            "keep",
            "--class",
            "policy",
            "--class-basis",
            "it is policy",
            "--read",
            "the statutes",
        ];
        let calls: [(&[&str], &[&str]); 5] = [
            (&blocked, &[]),
            (&blocked[..4], &["--to", "concierge"]),
            (&ask, &[]),
            (&ask, &["--to", "operator"]),
            (&ask, &["--to", "concierge"]),
        ];
        for (call, to) in calls {
            let args: Vec<String> = ["sp-x"]
                .iter()
                .chain(call)
                .chain(to)
                .chain(&["--actor", "mender"])
                .map(|a| a.to_string())
                .collect();
            let (code, out) = super::dispatch(&args);
            assert_eq!(code, REFUSED, "{call:?} {to:?}: {out}");
            assert!(
                out.contains("work mender outcome <spec>") && out.contains("unsure"),
                "{out}"
            );
            assert!(!sent.exists(), "{call:?} {to:?} sent mail");
        }
        for verb in ["ask", "blocked"] {
            assert!(
                gate(verb, &v(&["x", "--actor", "builder"])).is_ok(),
                "{verb}"
            );
        }
    }

    #[test_id(t2m4mga)]
    #[test]
    fn only_the_mender_runs_the_mender_tool_and_it_forwards_verbatim() {
        for sub in [
            "start",
            "pack",
            "diff",
            "bead",
            "paths",
            "attribution",
            "rerun",
            "members",
            "failures",
            "passes",
            "verdicts",
            "landing",
            "triaged",
            "diagnose",
            "outcome",
            "death",
        ] {
            assert!(
                gate("mender", &v(&[sub, "s", "--actor", "mender"])).is_ok(),
                "{sub}"
            );
            assert_eq!(
                gate("mender", &v(&[sub, "s", "--actor", "builder"]))
                    .unwrap_err()
                    .0,
                REFUSED,
                "{sub}"
            );
        }
        assert_eq!(
            gate("mender", &v(&["delete", "s", "--actor", "mender"]))
                .unwrap_err()
                .0,
            REFUSED,
            "an operation the table does not name is refused"
        );
        assert_eq!(
            plan(
                "sp",
                "mender",
                "-",
                &call(&["outcome", "s", "return", "--checks", "x"], "mender")
            )
            .unwrap(),
            vec![tool("mender", &["outcome", "s", "return", "--checks", "x"])]
        );
    }

    #[test_id(trs342w)]
    #[test]
    fn the_departure_may_file_the_item_its_entry_lands_on() {
        let sent = [
            "Steward departure: sp-x",
            "--for",
            "builder",
            "--repo",
            "deck",
            "--actor",
            ::bead::steward::OVERRULER,
        ]
        .map(String::from);
        assert_eq!(gate("file", &sent), Ok(()));
    }

    #[test_id(tj4zvm2)]
    #[test]
    fn a_ruling_may_file_the_item_it_lands_on() {
        let sent = [
            "Steward ruling: product brief of deck on ask sp-a",
            "--for",
            "builder",
            "--repo",
            "deck",
            "--actor",
            ::bead::steward::RULER,
        ]
        .map(String::from);
        assert_eq!(gate("file", &sent), Ok(()));
    }

    #[test_id(twctfjr)]
    #[test]
    fn the_stewards_dispatcher_may_file_its_pass() {
        let request = ::bead::steward::filing("Steward pass: sp-x t1", "deck", 1);
        assert_eq!(request[..3], ["work", "-", "file"]);
        let sent = request[3..].to_vec();
        assert_eq!(gate("file", &sent), Ok(()));
        let mut with_body = sent.clone();
        let actor = with_body.split_off(with_body.len() - 2);
        with_body.extend(["--stdin".into(), "Item: sp-x".into()]);
        with_body.extend(actor);
        let steps = plan("sp", "file", "-", &split_reserved(&with_body)).unwrap();
        let Step::Tool { program, args, .. } = &steps[0] else {
            panic!("{steps:?}")
        };
        assert_eq!(*program, "bead.sh");
        assert!(
            args.windows(2).any(|w| w == ["--for", "steward"]),
            "{args:?}"
        );
        assert!(
            args.windows(2).any(|w| w == ["--priority", "1"]),
            "{args:?}"
        );
    }

    #[test_id(t2529uy)]
    #[test]
    fn the_hold_diagnosis_verbs_are_the_wardens_and_the_sweep_may_file_and_note_but_not_run_them() {
        for sub in ["read", "verdict"] {
            assert!(
                gate("mender", &v(&["hold", sub, "s", "--actor", "warden"])).is_ok(),
                "{sub}"
            );
            for other in ["mender", "builder", "reconciler"] {
                assert_eq!(
                    gate("mender", &v(&["hold", sub, "s", "--actor", other]))
                        .unwrap_err()
                        .0,
                    REFUSED,
                    "{sub} by {other}"
                );
            }
        }
        assert!(gate(
            "file",
            &v(&[
                "t",
                "--for",
                "groomer",
                "--repo",
                "r",
                "--actor",
                "reconciler"
            ])
        )
        .is_ok());
        assert!(gate("note-on", &v(&["sp-x1", "n", "--actor", "reconciler"])).is_ok());
        assert!(gate(
            "file",
            &v(&[
                "t",
                "--for",
                "warden",
                "--repo",
                "r",
                "--body-file",
                "-",
                "--stdin",
                "b",
                "--actor",
                "strand"
            ])
        )
        .is_ok());
        assert!(gate("note-on", &v(&["sp-x1", "n", "--actor", "strand"])).is_ok());
        assert_eq!(
            gate("reopen", &v(&["sp-x1", "--actor", "reconciler"]))
                .unwrap_err()
                .0,
            REFUSED
        );
    }

    #[test_id(tkt551o)]
    #[test]
    fn the_allowed_persona_passes() {
        assert!(gate(
            "groom",
            &v(&["close", "sp-x1", "--evidence", "e", "--actor", "groomer"])
        )
        .is_ok());
        assert!(gate("queue", &v(&["eject", "sp-x1", "--actor", "czar"])).is_ok());
        assert!(gate("census", &v(&["--with-suppressed", "--actor", "mimir"])).is_ok());
    }

    #[test_id(t502y9y)]
    #[test]
    fn a_tool_subcommand_absent_from_the_table_is_refused_for_everyone() {
        assert_eq!(
            gate("queue", &v(&["flush", "--actor", "czar"]))
                .unwrap_err()
                .0,
            REFUSED
        );
        assert_eq!(
            gate("groom", &v(&["--actor", "groomer"])).unwrap_err().0,
            REFUSED
        );
    }

    #[test_id(t5zv3nl)]
    #[test]
    fn hel_is_a_read_only_dry_run_for_the_czar_alone() {
        let ok = |xs: &[&str], who: &str| plan("sp", "hel", "-", &call(xs, who));
        assert_eq!(
            ok(&["--dry-run"], "czar").unwrap(),
            vec![tool("hel", &["--dry-run"])]
        );
        assert!(ok(&["--dry-run", "--no-fetch"], "czar").is_ok());
        for bad in [
            &["--all"][..],
            &[][..],
            &["sp-x1"][..],
            &["--dry-run", "--all"][..],
            &["reap-stale"][..],
        ] {
            assert!(ok(bad, "czar").is_err(), "{bad:?}");
        }
        assert_eq!(
            gate("hel", &v(&["--dry-run", "--actor", "builder"]))
                .unwrap_err()
                .0,
            REFUSED
        );
        assert!(gate("hel", &v(&["--dry-run", "--actor", "czar"])).is_ok());
    }

    #[test_id(t1zww9t)]
    #[test]
    fn bound_verbs_need_no_persona() {
        assert!(gate("show", &[]).is_ok());
        assert!(gate("note", &v(&["hi"])).is_ok());
    }

    #[test_id(te6euu6)]
    #[test]
    fn a_second_actor_is_refused() {
        assert_eq!(
            gate(
                "note-on",
                &v(&["sp-x1", "--actor", "czar", "--actor", "builder"])
            )
            .unwrap_err()
            .0,
            REFUSED
        );
    }

    #[test_id(tvktxfp)]
    #[test]
    fn split_reserved_takes_the_trailer_only() {
        let c = split_reserved(&v(&["a", "-", "--stdin", "body", "--actor", "ops"]));
        assert_eq!(c.args, v(&["a", "-"]));
        assert_eq!(c.stdin.as_deref(), Some("body"));
        assert_eq!(c.actor.as_deref(), Some("ops"));
    }

    // ---- reads ----

    #[test_id(t8s63l8)]
    #[test]
    fn read_shows_another_bead() {
        assert_eq!(
            plan("sp", "read", "sp-me", &call(&["sp-x1", "--json"], "spike")).unwrap(),
            vec![Step::Read {
                id: s("sp-x1"),
                json: true
            }]
        );
        assert_eq!(
            plan("sp", "read", "sp-me", &call(&["sp-x1"], "spike")).unwrap(),
            vec![Step::Read {
                id: s("sp-x1"),
                json: false
            }]
        );
        assert!(plan("sp", "read", "sp-me", &call(&["not-an-id"], "spike")).is_err());
        assert!(plan(
            "sp",
            "read",
            "sp-me",
            &call(&["sp-x1", "-C", "elsewhere"], "spike")
        )
        .is_err());
    }

    #[test_id(tbaq31l)]
    #[test]
    fn a_work_list_asks_the_store_for_bare_lifecycle_rows() {
        assert_eq!(
            lifecycle_list_args(&[], false),
            ["list", "--live", "--bare"]
        );
        assert_eq!(
            lifecycle_list_args(&["READY".into()], false),
            ["list", "--state", "READY", "--cached", "--bare"]
        );
        assert_eq!(
            lifecycle_list_args(&[], true),
            ["list", "--cached", "--bare"]
        );
    }

    #[test_id(tm79n13)]
    #[test]
    fn list_filters_by_lifecycle_state_and_content() {
        assert_eq!(
            plan(
                "sp",
                "list",
                "-",
                &call(
                    &["--state", "ready,rework", "--label", "plan", "--json"],
                    "warden"
                )
            )
            .unwrap(),
            vec![Step::LcList {
                states: v(&["READY", "REWORK"]),
                all: false,
                filters: v(&["--label", "plan"]),
                json: true,
                full: false,
                limit: None
            }]
        );
        assert!(plan("sp", "list", "-", &call(&["--db", "x"], "warden")).is_err());
        assert!(
            plan("sp", "list", "-", &call(&["--state", "closed"], "warden")).is_err(),
            "a bd status word is not a lifecycle state"
        );
        assert!(plan("sp", "list", "-", &call(&["--limit", "many"], "warden")).is_err());
    }

    #[test_id(tq54smt)]
    #[test]
    fn list_json_projects_unless_full() {
        let Ok(Step::LcList { full, .. }) =
            plan("sp", "list", "-", &call(&["--json", "--full"], "groomer"))
                .map(|mut p| p.remove(0))
        else {
            panic!("not a list")
        };
        assert!(full);
        let row = serde_json::json!({"id": "sp-a", "title": "t", "description": "d".repeat(5000), "notes": "n", "labels": ["x"], "lifecycle_state": "READY", "lifecycle_holds": []});
        let p = project_row(&row);
        assert_eq!(p["title"], "t");
        assert_eq!(p["lifecycle_state"], "READY");
        assert!(p.get("description").is_none() && p.get("notes").is_none());
        let many: Vec<_> = (0..400).map(|_| project_row(&row)).collect();
        assert!(
            serde_json::to_string(&many).unwrap().len() <= 64 * 1024,
            "four hundred open beads must still fit the 64 KiB reply bound"
        );
        assert!(
            serde_json::to_string(&row).unwrap().len() * 400 > 64 * 1024,
            "the fixture's full list must exceed the bound"
        );
    }

    #[test_id(t9brk7a)]
    #[test]
    fn list_refuses_bds_status_and_names_the_lifecycle_flag() {
        let e = plan("sp", "list", "-", &call(&["--status", "open"], "warden")).unwrap_err();
        assert!(e.1.contains("--state"), "{}", e.1);
    }

    #[test_id(tvpsjtp)]
    #[test]
    fn show_replaces_bds_status_word_with_the_lifecycle_state() {
        let bd = "○ sp-1 · title   [P2 · OPEN]\nOwner: x\n";
        let row = r#"{"bead":{"state":"SUBMITTED","holds":"[\"wait\"]","reason":"snooze-until:9","holder":null},"delivery":null}"#;
        let out = with_lifecycle(bd, row);
        assert!(
            out.starts_with("○ sp-1 · title   [P2 · SUBMITTED]\n"),
            "{out}"
        );
        assert!(!out.contains("OPEN"), "{out}");
        assert!(out.contains("LIFECYCLE: SUBMITTED\n  holds:"), "{out}");
        assert!(out.contains("  reason: snooze-until:9\n"), "{out}");
        assert!(!out.contains("holder"), "{out}");
    }

    fn red_row(at: &str, digest: &str) -> serde_json::Value {
        serde_json::json!({"issue_id": "sp-1", "event_type": "eject-failure", "new_value": digest, "actor": "batcher", "created_at": at})
    }

    #[test_id(ttfpb0e)]
    #[test]
    fn last_red_prints_only_the_newest_digest_verbatim_after_the_lifecycle_block() {
        let shown = "t\n\nLIFECYCLE: SUBMITTED\n  tip: bbb\n";
        let rows = [
            red_row("2026-01-01 00:00:00", "tip aaa\nFAIL old"),
            red_row(
                "2026-01-02 00:00:00",
                "tip bbb\nFAIL new_test at x.rs:1\n  boom",
            ),
        ];
        let out = with_last_red(shown, &rows, Some("bbb"));
        assert!(out.starts_with(shown), "{out}");
        assert!(out.contains("LAST RED (eject-failure, 2026-01-02 00:00:00 by batcher)\n  tip bbb\n  FAIL new_test at x.rs:1\n    boom\n"), "{out}");
        assert!(!out.contains("old"), "{out}");
    }

    #[test_id(ta2m0fl)]
    #[test]
    fn last_red_prints_the_inherited_line_and_only_the_charged_step() {
        let digest = "tip bbb\nwhy inherited from the base, not charged to this branch: test-b.sh\nSTEP test-d.sh\n  boom\n";
        let rows = [red_row("2026-01-02 00:00:00", digest)];
        let out = with_last_red("t\n", &rows, Some("bbb"));
        assert!(
            out.contains("  why inherited from the base, not charged to this branch: test-b.sh\n  STEP test-d.sh\n"),
            "{out}"
        );
        assert!(!out.contains("STEP test-b.sh"), "{out}");
    }

    #[test_id(t9pn63d)]
    #[test]
    fn last_red_leaves_the_text_alone_when_no_red_was_recorded() {
        assert_eq!(with_last_red("t\n", &[], Some("x")), "t\n");
    }

    #[test_id(ti0bsxx)]
    #[test]
    fn last_red_says_when_the_judged_tip_is_not_the_beads_tip() {
        let rows = [red_row("2026-01-02 00:00:00", "tip aaa\nFAIL t")];
        assert!(with_last_red("t\n", &rows, Some("bbb"))
            .contains("judged tip aaa; the bead's tip is now bbb\n"));
        assert!(!with_last_red("t\n", &rows, Some("aaa")).contains("judged tip"));
    }

    #[test_id(tz3zsrt)]
    #[test]
    fn show_composes_the_last_red_after_the_lifecycle_with_the_rows_tip() {
        let row = r#"{"bead":{"state":"SUBMITTED","tip":"bbb"},"delivery":null}"#;
        let red = [red_row("2026-01-02 00:00:00", "tip aaa\nFAIL t")];
        let out = show_text("○ sp-1 · t   [P2 · OPEN]\n", row, Ok(red.to_vec()));
        let (life, last) = (
            out.find("LIFECYCLE: SUBMITTED").unwrap(),
            out.find("LAST RED (").unwrap(),
        );
        assert!(
            life < last && out.contains("judged tip aaa; the bead's tip is now bbb"),
            "{out}"
        );
        assert_eq!(
            show_text("t\n", row, Ok(vec![])),
            with_lifecycle("t\n", row)
        );
    }

    #[test_id(t3dj6n2)]
    #[test]
    fn show_survives_a_failed_fact_read_with_one_line() {
        let row = r#"{"bead":{"state":"SUBMITTED"},"delivery":null}"#;
        let out = show_text("t\n", row, Err("db\n down".into()));
        assert!(
            out.starts_with(&with_lifecycle("t\n", row))
                && out.ends_with("LAST RED: cannot tell: db down\n"),
            "{out}"
        );
    }

    fn logs_fixture() -> (testkit::TempDir, Vec<serde_json::Value>) {
        let run = testkit::TempDir::new("work-logs");
        let id = spira_config::sendback::keep(
            run.path(),
            "gate",
            &[("trial.out".to_string(), b"FAIL test-b".to_vec())],
            7,
            1000,
        )
        .unwrap();
        let rows = vec![
            serde_json::json!({"issue_id": "sp-1", "event_type": LOGS_KIND, "new_value": id, "actor": "gate", "at": "1000"}),
        ];
        (run, rows)
    }

    #[test_id(tsdsnin)]
    #[test]
    fn logs_lists_the_entry_and_its_files_and_prints_one_of_them() {
        let (run, rows) = logs_fixture();
        let (code, out) = logs_out(&rows, run.path(), &[]);
        assert_eq!(code, 0);
        assert!(
            out.contains("gate gate-1000-0") && out.contains("trial.out 11 bytes"),
            "{out}"
        );
        assert_eq!(
            logs_out(&rows, run.path(), &[s("gate-1000-0"), s("trial.out")]),
            (0, s("FAIL test-b"))
        );
    }

    #[test_id(tcy4iaf)]
    #[test]
    fn logs_refuses_an_entry_the_bead_has_no_fact_for() {
        let (run, rows) = logs_fixture();
        let other = spira_config::sendback::keep(
            run.path(),
            "gate",
            &[("trial.out".to_string(), b"x".to_vec())],
            7,
            2000,
        )
        .unwrap();
        let (code, out) = logs_out(&rows, run.path(), &[other, s("trial.out")]);
        assert_eq!(code, REFUSED, "{out}");
    }

    #[test_id(tehn52v)]
    #[test]
    fn logs_lists_the_newest_entry_first() {
        let rows: Vec<serde_json::Value> = [("a-1-0", "1"), ("b-2-0", "2")]
            .iter()
            .map(|(id, at)| serde_json::json!({"issue_id": "sp-1", "event_type": LOGS_KIND, "new_value": id, "actor": "x", "at": at}))
            .collect();
        let ids: Vec<String> = entries_of(&rows).into_iter().map(|e| e.2).collect();
        assert_eq!(ids, ["b-2-0", "a-1-0"]);
    }

    #[test_id(ti7yjjr)]
    #[test]
    fn show_names_work_logs_when_the_bead_has_kept_entries() {
        assert!(with_logs(s("T\n"), 1).ends_with("LOGS: 1 kept — work logs\n"));
        assert_eq!(with_logs(s("T\n"), 0), "T\n");
    }

    fn scripted<'a>(
        answer: &str,
        seen: &'a std::cell::RefCell<Vec<Vec<String>>>,
    ) -> impl Fn(&[String]) -> Result<String, content_sql::Failure> + 'a {
        let answer = answer.to_string();
        move |a: &[String]| {
            seen.borrow_mut().push(a.to_vec());
            Ok(answer.clone())
        }
    }

    #[test_id(ta7q2re)]
    #[test]
    fn search_asks_the_reader_once_and_prints_id_priority_title_without_a_status_word() {
        let seen = std::cell::RefCell::new(Vec::new());
        let reader = scripted(
            r#"[{"id":"sp-a1","title":"merge queue stalls","priority":1,"status":"open"},{"id":"sp-b2","title":"queue docs","priority":3,"status":"closed"}]"#,
            &seen,
        );
        let step = Step::Search {
            query: s("merge queue"),
            limit: Some(s("7")),
            json: false,
        };
        let (code, out) = run_read(step, &reader);
        assert_eq!(
            (code, out.as_str()),
            (0, "sp-a1 P1 merge queue stalls\nsp-b2 P3 queue docs")
        );
        assert_eq!(
            *seen.borrow(),
            vec![v(&["search", "merge queue", "--limit", "7"])]
        );
    }

    #[test_id(t24aagw)]
    #[test]
    fn search_json_passes_the_readers_rows_through_and_a_read_json_is_the_readers_show() {
        let seen = std::cell::RefCell::new(Vec::new());
        let reader = scripted(r#"[{"id":"sp-a1"}]"#, &seen);
        let (_, out) = run_read(
            Step::Search {
                query: s("q"),
                limit: None,
                json: true,
            },
            &reader,
        );
        assert_eq!(out, r#"[{"id":"sp-a1"}]"#);
        let (_, out) = run_read(
            Step::Read {
                id: s("sp-a1"),
                json: true,
            },
            &reader,
        );
        assert_eq!(out, r#"[{"id":"sp-a1"}]"#);
        assert_eq!(
            *seen.borrow(),
            vec![v(&["search", "q"]), v(&["show", "sp-a1"])]
        );
    }

    #[test_id(ts6ojdw)]
    #[test]
    fn a_reader_failure_is_cannot_tell_with_its_text_and_nothing_else_is_tried() {
        let reader = |_: &[String]| -> Result<String, content_sql::Failure> {
            Err(content_sql::Failure::Store(
                "the held connection is gone".into(),
            ))
        };
        for step in [
            Step::Search {
                query: s("q"),
                limit: None,
                json: false,
            },
            Step::Read {
                id: s("sp-a1"),
                json: true,
            },
        ] {
            let (code, out) = run_read(step, &reader);
            assert_eq!(code, CANNOT_TELL);
            assert!(out.contains("the held connection is gone"), "{out}");
        }
    }

    #[test_id(tz1bdlu)]
    #[test]
    fn a_search_reply_that_is_not_json_is_cannot_tell_and_a_missing_priority_is_a_question_mark() {
        let seen = std::cell::RefCell::new(Vec::new());
        let step = || Step::Search {
            query: s("q"),
            limit: None,
            json: false,
        };
        let (code, _) = run_read(step(), &scripted("not json", &seen));
        assert_eq!(code, CANNOT_TELL);
        let (code, out) = run_read(step(), &scripted(r#"[{"id":"sp-a1","title":"t"}]"#, &seen));
        assert_eq!((code, out.as_str()), (0, "sp-a1 P? t"));
    }

    #[test_id(t50m1us)]
    #[test]
    fn a_filtered_list_asks_the_reader_once_per_id_chunk_and_never_forks_bd() {
        let ids: Vec<String> = (0..LIST_ID_CHUNK + 1)
            .map(|i| format!("sp-{i:04}"))
            .collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let seen = std::cell::RefCell::new(Vec::new());
        let reader = scripted("[]", &seen);
        for chunk in refs.chunks(LIST_ID_CHUNK) {
            content_chunk(&reader, chunk, &v(&["--label", "repo:spira"]), false).unwrap();
        }
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2, "401 ids are two requests");
        assert_eq!(
            seen[0][..6],
            v(&[
                "list",
                "--all",
                "--limit",
                "0",
                "--id",
                &ids[..LIST_ID_CHUNK].join(",")
            ])[..]
        );
        assert_eq!(seen[0][6..], v(&["--label", "repo:spira", "--brief"])[..]);
        assert_eq!(seen[1][5], ids[LIST_ID_CHUNK]);
    }

    #[test_id(trnoit6)]
    #[test]
    fn a_full_list_asks_for_the_whole_row() {
        let seen = std::cell::RefCell::new(Vec::new());
        let reader = scripted("[]", &seen);
        content_chunk(&reader, &["sp-a"], &[], true).unwrap();
        assert!(!seen.borrow()[0].contains(&s("--brief")));
    }

    #[test_id(tvxk8ky)]
    #[test]
    fn search_needs_a_query() {
        assert_eq!(
            plan("sp", "search", "-", &call(&["merge queue"], "groomer")).unwrap(),
            vec![Step::Search {
                query: s("merge queue"),
                limit: None,
                json: false
            }]
        );
        assert_eq!(
            plan(
                "sp",
                "search",
                "-",
                &call(&["merge queue", "--limit", "5", "--json"], "groomer")
            )
            .unwrap(),
            vec![Step::Search {
                query: s("merge queue"),
                limit: Some(s("5")),
                json: true
            }]
        );
        assert!(plan("sp", "search", "-", &call(&["--status", "open"], "groomer")).is_err());
    }

    #[test_id(t6d91g4)]
    #[test]
    fn open_items_names_its_repo_and_refuses_without_one_with_the_usage_line() {
        assert_eq!(
            plan(
                "sp",
                "open-items",
                "-",
                &call(&["--repo", "spira", "--exclude", "sp-a"], "skuld")
            )
            .unwrap(),
            vec![Step::OpenItems {
                repo: s("spira"),
                exclude: v(&["sp-a"]),
                in_flight: false,
                json: false
            }]
        );
        assert_eq!(
            plan(
                "sp",
                "open-items",
                "-",
                &call(
                    &["--json", "--exclude", "sp-a1,sp-b2", "--repo", "spira"],
                    "skuld"
                )
            )
            .unwrap(),
            vec![Step::OpenItems {
                repo: s("spira"),
                exclude: v(&["sp-a1", "sp-b2"]),
                in_flight: false,
                json: true
            }]
        );
        assert_eq!(
            plan(
                "sp",
                "open-items",
                "-",
                &call(&["--repo", "spira", "--in-flight"], "skuld")
            )
            .unwrap(),
            vec![Step::OpenItems {
                repo: s("spira"),
                exclude: vec![],
                in_flight: true,
                json: false
            }]
        );
        for args in [
            &[][..],
            &["--exclude", "sp-a"],
            &["--repo", ""],
            &["--repo", "--json"],
        ] {
            let (code, out) = plan("sp", "open-items", "-", &call(args, "skuld")).unwrap_err();
            assert_eq!(code, CANNOT_TELL, "{args:?}");
            assert!(
                out.contains(
                    "work open-items --repo <name> [--exclude <id,…>] [--in-flight] [--json]"
                ),
                "{args:?}: {out}"
            );
        }
        assert!(plan(
            "sp",
            "open-items",
            "-",
            &call(&["--repo", "spira", "--exclude", "nope"], "skuld")
        )
        .is_err());
    }

    // ---- writes ----

    #[test_id(tysrdp8)]
    #[test]
    fn note_on_takes_text_or_stdin() {
        assert_eq!(
            plan("sp", "note-on", "-", &call(&["sp-x1", "hi"], "czar")).unwrap(),
            vec![Step::Bd {
                args: v(&["note", "sp-x1", "hi", "--writer", "note-on:czar"]),
                stdin: None
            }]
        );
        let c = split_reserved(&v(&[
            "sp-x1",
            "-",
            "--stdin",
            "long `prose`",
            "--actor",
            "czar",
        ]));
        assert_eq!(
            plan("sp", "note-on", "-", &c).unwrap(),
            vec![Step::Bd {
                args: v(&["note", "sp-x1", "--stdin", "--writer", "note-on:czar"]),
                stdin: Some("long `prose`".into())
            }]
        );
        assert!(
            plan("sp", "note-on", "-", &call(&["sp-x1", "-"], "czar")).is_err(),
            "- with nothing on stdin"
        );
        assert!(plan("sp", "note-on", "-", &call(&["sp-x1"], "czar")).is_err());
    }

    #[test_id(tq950mj)]
    #[test]
    fn labels_are_one_label_and_never_poison() {
        assert_eq!(
            plan(
                "sp",
                "label-add",
                "-",
                &call(&["sp-x1", "overseer"], "groomer")
            )
            .unwrap(),
            vec![Step::Bd {
                args: v(&["label", "add", "sp-x1", "overseer"]),
                stdin: None
            }]
        );
        assert_eq!(
            plan(
                "sp",
                "label-remove",
                "-",
                &call(&["sp-x1", "lane:foo"], "groomer")
            )
            .unwrap(),
            vec![Step::Bd {
                args: v(&["label", "remove", "sp-x1", "lane:foo"]),
                stdin: None
            }]
        );
        assert!(plan("sp", "label-add", "-", &call(&["sp-x1", "a,b"], "groomer")).is_err());
        assert_eq!(
            plan(
                "sp",
                "label-remove",
                "-",
                &call(&["sp-x1", POISON_LABEL], "groomer")
            )
            .unwrap_err()
            .0,
            REFUSED
        );
    }

    #[test_id(tbp8xhr)]
    #[test]
    fn dep_add_goes_through_bead_sh_and_checks_the_type() {
        assert_eq!(
            plan("sp", "dep-add", "-", &call(&["sp-a1", "sp-b2"], "ops")).unwrap(),
            vec![tool("bead.sh", &["dep", "add", "sp-a1", "sp-b2"])]
        );
        assert!(plan(
            "sp",
            "dep-add",
            "-",
            &call(&["sp-a1", "sp-b2", "--type", "weird"], "ops")
        )
        .is_err());
        assert!(plan("sp", "dep-add", "-", &call(&["sp-a1"], "ops")).is_err());
    }

    #[test_id(tz7vej0)]
    #[test]
    fn relate_is_a_relates_edge() {
        assert_eq!(
            plan("sp", "relate", "-", &call(&["sp-a1", "sp-b2"], "groomer")).unwrap(),
            vec![Step::Bd {
                args: v(&["dep", "relate", "sp-a1", "sp-b2"]),
                stdin: None
            }]
        );
    }

    #[test_id(tyxocpp)]
    #[test]
    fn reopen_and_close_other_need_evidence() {
        assert!(plan("sp", "reopen", "-", &call(&["sp-a1"], "czar")).is_err());
        assert_eq!(
            plan(
                "sp",
                "reopen",
                "-",
                &call(&["sp-a1", "--evidence", "red on main"], "czar")
            )
            .unwrap(),
            vec![
                Step::Tool {
                    program: "spira-lc",
                    args: v(&["reopen", "sp-a1", "operator-reopen", "czar"]),
                    stdin: None
                },
                Step::Bd {
                    args: v(&["note", "sp-a1", "--stdin", "--writer", "reopen:czar"]),
                    stdin: Some("reopened by czar: red on main".into())
                },
            ]
        );
        assert!(plan("sp", "close-other", "-", &call(&["sp-a1"], "czar")).is_err());
        assert_eq!(
            plan(
                "sp",
                "close-other",
                "-",
                &call(&["sp-a1", "--evidence", "duplicate of sp-b2"], "czar")
            )
            .unwrap(),
            vec![tool(
                "groomer",
                &["close", "sp-a1", "--evidence", "duplicate of sp-b2"]
            )]
        );
    }

    #[test_id(thqvfs1)]
    #[test]
    fn file_for_a_persona_also_creates_the_lifecycle_row() {
        let c = split_reserved(&v(&[
            "a title",
            "--for",
            "builder",
            "--repo",
            "spira",
            "--body-file",
            "-",
            "--stdin",
            "body",
            "--actor",
            "warden",
        ]));
        assert_eq!(
            plan("sp", "file", "-", &c).unwrap(),
            vec![
                Step::Tool {
                    program: "bead.sh",
                    args: v(&[
                        "file",
                        "a title",
                        "--for",
                        "builder",
                        "--repo",
                        "spira",
                        "--body-file",
                        "-"
                    ]),
                    stdin: Some("body".into())
                },
                Step::CreateRow {
                    repo: "spira".into()
                }
            ]
        );
        let rec = plan(
            "sp",
            "file",
            "-",
            &call(
                &["a finding", "--kind", "insight", "--repo", "spira"],
                "groomer",
            ),
        )
        .unwrap();
        assert_eq!(rec.len(), 1, "a record is no work: no lifecycle row");
    }

    #[test_id(t0e3s2s)]
    #[test]
    fn a_contract_fix_filing_reaches_bead_sh_and_its_guard_admits_it() {
        let given = [
            "T",
            "--for",
            "source-check",
            "--repo",
            "deck",
            "--contract-fix",
            "--answer-refusal",
        ];
        let steps = plan("sp", "file", "-", &call(&given, "source-check-dispatch")).unwrap();
        let Step::Tool { args, .. } = &steps[0] else {
            panic!("{steps:?}")
        };
        assert!(
            !args.iter().any(|a| a == "--answer-refusal"),
            "bead.sh knows no such flag: {args:?}"
        );
        let fix = args.iter().any(|a| a == "--contract-fix");
        let labels = ::bead::with_contract_fix("source-check,repo:deck".into(), fix);
        let labels: Vec<String> = labels.split(',').map(str::to_string).collect();
        assert!(
            labels.iter().any(|l| l == "repo-contract-fix"),
            "{labels:?}"
        );
        let unmet = ::bead::filing::Contract::new("spira", |_| {
            Ok(::bead::filing::CheckRun {
                code: Some(1),
                stdout: "not met checks\n".into(),
                ..Default::default()
            })
        });
        let admit =
            |labels: &[String]| ::bead::filing::contract_guard("deck", labels, &unmet, &|_| None);
        assert!(admit(&labels).is_ok());
        assert!(admit(&labels[..2]).is_err());
    }

    #[test_id(t1vz8oi)]
    #[test]
    fn only_a_refusing_exit_is_answered_as_a_refusal() {
        let said = super::refusal_answer(&(2, "bead: refusing: no\n".into())).expect("a refusal");
        assert_eq!(
            drafts::Filing::decode(&said),
            Some(drafts::Filing::Refused("bead: refusing: no".into()))
        );
        for code in [0, 4, 75, 124] {
            assert_eq!(super::refusal_answer(&(code, "x".into())), None, "{code}");
        }
    }

    #[test_id(te7u48e)]
    #[test]
    fn file_passes_the_issue_statement_on_to_bead_sh() {
        for statement in [&["--issue", "github:o/r#7"][..], &["--no-issue"][..]] {
            let mut given = vec!["T", "--for", "skuld", "--repo", "r"];
            given.extend(statement);
            let steps = plan("sp", "file", "-", &call(&given, "concierge")).unwrap();
            let Step::Tool { program, args, .. } = &steps[0] else {
                panic!("{steps:?}")
            };
            assert_eq!(*program, "bead.sh");
            assert!(args.ends_with(&v(statement)), "{args:?}");
        }
    }

    #[test_id(t9ya7lu)]
    #[test]
    fn file_refuses_a_bad_shape() {
        assert!(
            plan("sp", "file", "-", &call(&["t"], "ops")).is_err(),
            "neither --for nor --kind"
        );
        assert!(plan(
            "sp",
            "file",
            "-",
            &call(
                &["t", "--for", "builder", "--kind", "insight", "--repo", "r"],
                "ops"
            )
        )
        .is_err());
        assert!(
            plan("sp", "file", "-", &call(&["t", "--for", "builder"], "ops")).is_err(),
            "no repo"
        );
        assert!(plan(
            "sp",
            "file",
            "-",
            &call(
                &[
                    "t",
                    "--for",
                    "builder",
                    "--repo",
                    "r",
                    "--body-file",
                    system_paths::ETC_PASSWD
                ],
                "ops"
            )
        )
        .is_err());
        assert!(plan(
            "sp",
            "file",
            "-",
            &call(&["t", "--for", "builder", "--repo", "r", "-l", "x"], "ops")
        )
        .is_err());
    }

    #[test_id(tkq5m9f)]
    #[test]
    fn a_dry_run_ask_forwards_the_flag_and_places_no_hold() {
        let p = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "q",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                    "--dry-run",
                ],
                "builder",
            ),
        )
        .unwrap();
        assert_eq!(p.len(), 1, "no AskHold: {p:?}");
        let Step::Ask { args, .. } = &p[0] else {
            panic!()
        };
        assert!(args.contains(&s("--dry-run")), "{args:?}");
    }

    #[test_id(tym9jwa)]
    #[test]
    fn a_concierge_ask_takes_no_class_and_holds_the_bound_bead() {
        let p = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "May I submit?",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                    "--to",
                    "concierge",
                ],
                "builder",
            ),
        )
        .unwrap();
        let Step::Ask { args, .. } = &p[0] else {
            panic!("{p:?}")
        };
        assert_eq!(args[..2], v(&["send", "concierge"])[..], "{args:?}");
        assert!(
            !args.contains(&s("--class")) && !args.contains(&s("--to")),
            "{args:?}"
        );
        assert_eq!(
            p[1..],
            [Step::AskHold {
                bead: s("sp-me1"),
                question: s("May I submit?")
            }]
        );
        let named = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "May I?",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                    "--to",
                    "operator",
                ],
                "builder",
            ),
        )
        .unwrap();
        let unnamed = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "May I?",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                ],
                "builder",
            ),
        )
        .unwrap();
        assert_eq!(named, unnamed);
    }

    #[test_id(tdeir39)]
    #[test]
    fn a_concierge_ask_with_a_class_or_an_unknown_recipient_is_refused() {
        let ask = |extra: &[&str]| {
            let args = [
                &[
                    "--subject",
                    "May I?",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                ][..],
                extra,
            ]
            .concat();
            plan("sp", "ask", "sp-me1", &call(&args, "builder"))
                .unwrap_err()
                .1
        };
        let classed = ask(&["--to", "concierge", "--class", "policy"]);
        assert!(
            classed.contains("--class is the operator's; a Concierge question has no class"),
            "{classed}"
        );
        let elsewhere = ask(&["--to", "elsewhere"]);
        assert!(
            elsewhere.contains("elsewhere") && elsewhere.contains("usage: work ask --subject"),
            "{elsewhere}"
        );
    }

    #[test_id(todolot)]
    #[test]
    fn a_source_check_ask_goes_to_the_concierge_and_never_the_operator() {
        let ask = |actor: &str, extra: &[&str]| {
            let base = [
                "--subject",
                "May I?",
                "--kind",
                "question",
                "--default",
                "d",
            ];
            plan(
                "sp",
                "ask",
                "sp-me1",
                &call(&[&base[..], extra].concat(), actor),
            )
        };
        for (actor, mailbox) in [("source-check", "concierge"), ("builder", "operator")] {
            let p = ask(actor, &[]).unwrap();
            let Step::Ask { args, .. } = &p[0] else {
                panic!("{p:?}")
            };
            assert_eq!(args[..2], v(&["send", mailbox])[..], "{actor}: {args:?}");
        }
        let (code, why) = ask("source-check", &["--to", "operator"]).unwrap_err();
        assert_eq!(code, REFUSED, "{why}");
        assert!(why.contains("--to concierge"), "{why}");
        ask("builder", &["--to", "operator"]).unwrap();
    }

    #[test_id(tj1t4ed)]
    #[test]
    fn a_source_check_blocked_call_to_the_operator_is_refused_and_sends_nothing() {
        let dir = testkit::TempDir::new("blocked-source-check");
        let sent = dir.path().join("sent");
        let mail = dir.path().join("mail");
        testkit::write_exe(
            &mail,
            &format!("#!/bin/sh\necho \"$@\" > '{}'\n", sent.display()),
        );
        let _env = testkit::env(&[("SPIRA_MAIL_SH", Some(&mail.to_string_lossy()))]);
        let blocked = |actor: &str, extra: &[&str]| {
            let args: Vec<String> = ["Has the run passed?", "--default", "wait"]
                .iter()
                .chain(extra)
                .chain(&["--actor", actor])
                .map(|a| a.to_string())
                .collect();
            super::cmd_blocked("sp-x", &args)
        };
        let classed = ["--class", "design", "--class-basis", "b", "--read", "r"];
        let named = [&["--to", "operator"][..], &classed].concat();
        for extra in [&classed[..], &named] {
            let (code, out) = blocked("source-check", extra);
            assert_eq!(code, REFUSED, "{extra:?}: {out}");
            assert!(out.contains("--to concierge"), "{extra:?}: {out}");
            assert!(!sent.exists(), "{extra:?}");
        }
        for (actor, extra, mailbox) in [
            ("source-check", &["--to", "concierge"][..], "concierge"),
            ("builder", &classed[..], "operator"),
        ] {
            let (_, out) = blocked(actor, extra);
            let argv = std::fs::read_to_string(&sent).unwrap();
            assert!(
                argv.starts_with(&format!("send {mailbox}")),
                "{argv}\n{out}"
            );
            std::fs::remove_file(&sent).unwrap();
        }
    }

    #[test_id(tbrg284)]
    #[test]
    fn an_ask_whose_question_is_a_flag_name_is_refused_with_the_usage() {
        for subject in ["--default", "", "  "] {
            let e = plan(
                "sp",
                "ask",
                "sp-me1",
                &call(
                    &["--subject", subject, "--kind", "question", "--default", "x"],
                    "mender",
                ),
            )
            .unwrap_err();
            assert!(e.1.contains("usage: work ask --subject"), "{e:?}");
        }
        assert!(plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "May I?",
                    "--kind",
                    "question",
                    "--default",
                    "x"
                ],
                "mender"
            )
        )
        .is_ok());
    }

    #[test_id(tmrko1u)]
    #[test]
    fn a_question_that_is_empty_or_a_flag_name_is_not_a_question() {
        for q in ["--default", "--default x", "", "  "] {
            assert!(not_a_question(q).is_some(), "{q:?}");
        }
        assert!(not_a_question("May I?").is_none());
    }

    #[test_id(tucck2n)]
    #[test]
    fn ask_builds_the_mail_with_the_persona_as_sender() {
        let p = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "Close sp-a1?",
                    "--kind",
                    "question",
                    "--default",
                    "yes",
                ],
                "groomer",
            ),
        )
        .unwrap();
        let Step::Ask {
            args,
            stdin,
            classify_as,
        } = &p[0]
        else {
            panic!()
        };
        assert_eq!(
            args[..4],
            v(&["send", "operator", "--from", "Groomer <groomer@spira>"])[..]
        );
        assert!(
            args.ends_with(&v(&["--bead", "sp-me1"])),
            "cites the bound bead by default: {args:?}"
        );
        assert!(stdin.contains("## Question\nClose sp-a1?") && stdin.contains("## Default\nyes"));
        assert_eq!(classify_as, "sp-me1");
        assert!(
            plan(
                "sp",
                "ask",
                "-",
                &call(&["--subject", "q", "--kind", "question"], "ops")
            )
            .is_err(),
            "no default"
        );
        assert!(plan(
            "sp",
            "ask",
            "-",
            &call(
                &["--subject", "q", "--kind", "bogus", "--default", "d"],
                "ops"
            )
        )
        .is_err());
        assert!(
            plan(
                "sp",
                "ask",
                "-",
                &call(
                    &[
                        "--subject",
                        "q",
                        "--kind",
                        "fyi",
                        "--default",
                        "d",
                        "--from",
                        "Ryan"
                    ],
                    "ops"
                )
            )
            .is_err(),
            "the sender is the broker's"
        );
        assert_eq!(display_name("batcher"), "Judge");
    }

    /// sp-v62vn follow-up: a restricted model asks through `work ask`; a question from a
    /// bound session also places the `ask` hold on the bound bead's row — the record dwarf's
    /// teardown reads to release the session operator-wait (the marker mail wrote is gone).
    #[test_id(t9gxrmw)]
    #[test]
    fn a_bound_question_holds_the_bound_bead_after_the_mail() {
        let p = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "May I?",
                    "--kind",
                    "question",
                    "--default",
                    "no",
                ],
                "builder",
            ),
        )
        .unwrap();
        assert_eq!(p.len(), 2, "{p:?}");
        assert!(
            matches!(&p[0], Step::Ask { .. }),
            "the question is delivered first: {p:?}"
        );
        assert_eq!(
            p[1],
            Step::AskHold {
                bead: s("sp-me1"),
                question: s("May I?")
            }
        );
        let p = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "q",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                    "--bead",
                    "sp-me1",
                ],
                "builder",
            ),
        )
        .unwrap();
        assert_eq!(
            p.last(),
            Some(&Step::AskHold {
                bead: s("sp-me1"),
                question: s("q")
            }),
            "citing its own bead explicitly"
        );
        // No hold for a question about another bead (the groomer's "Close <id>?"), for an
        // fyi, nor for an unbound caller (nothing of its own to wait on).
        let other = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "q",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                    "--bead",
                    "sp-other",
                ],
                "groomer",
            ),
        )
        .unwrap();
        assert!(
            !other.iter().any(|x| matches!(x, Step::AskHold { .. })),
            "{other:?}"
        );
        let fyi = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &["--subject", "q", "--kind", "note", "--default", "d"],
                "builder",
            ),
        )
        .unwrap();
        assert!(
            !fyi.iter().any(|x| matches!(x, Step::AskHold { .. })),
            "{fyi:?}"
        );
        let unbound = plan(
            "sp",
            "ask",
            "-",
            &call(
                &["--subject", "q", "--kind", "question", "--default", "d"],
                "groomer",
            ),
        )
        .unwrap();
        assert!(
            !unbound.iter().any(|x| matches!(x, Step::AskHold { .. })),
            "{unbound:?}"
        );
    }

    /// sp-v62vn follow-up: the broker's `mail` ran without BEAD_ID, which mail reads as "not
    /// a dwarf", so its escalation-class check never ran and an unclassed question went
    /// straight to the operator. Every ask step now carries the id mail classifies by —
    /// bound, citing another bead, or bound to nothing at all.
    #[test_id(tm5wk41)]
    #[test]
    fn every_ask_is_sent_for_classification() {
        let classify = |bound: &str, extra: &[&str]| {
            let args = [
                &["--subject", "q", "--kind", "question", "--default", "d"][..],
                extra,
            ]
            .concat();
            match &plan("sp", "ask", bound, &call(&args, "builder")).unwrap()[0] {
                Step::Ask { classify_as, .. } => classify_as.clone(),
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(classify("sp-me1", &[]), "sp-me1");
        assert_eq!(classify("sp-me1", &["--bead", "sp-other"]), "sp-other");
        assert_eq!(
            classify("-", &[]),
            "-",
            "an unbound caller is a persona asking too"
        );
        // and --class rides through for mail to judge, never decided here
        let p = plan(
            "sp",
            "ask",
            "sp-me1",
            &call(
                &[
                    "--subject",
                    "q",
                    "--kind",
                    "question",
                    "--default",
                    "d",
                    "--class",
                    "policy",
                ],
                "builder",
            ),
        )
        .unwrap();
        let Step::Ask { args, .. } = &p[0] else {
            panic!()
        };
        assert!(
            args.windows(2).any(|w| w == v(&["--class", "policy"])),
            "{args:?}"
        );
    }

    #[test_id(tqcggaa)]
    #[test]
    fn ask_kinds_are_the_kinds_mail_can_deliver() {
        let dir = spira_config::resolve::locate_home_for_process()
            .unwrap()
            .join("mail/kinds");
        let mut on_disk: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| {
                e.unwrap()
                    .path()
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|k| k != "report")
            .collect();
        on_disk.sort();
        assert_eq!(on_disk, MAIL_KINDS);
        assert!(
            plan(
                "sp",
                "ask",
                "-",
                &call(
                    &["--subject", "q", "--kind", "fyi", "--default", "d"],
                    "ops"
                )
            )
            .is_err(),
            "fyi has no template"
        );
    }

    // ---- tools ----

    #[test_id(tbdhlys)]
    #[test]
    fn tools_forward_their_subcommand_and_stdin() {
        let c = split_reserved(&v(&[
            "file",
            "a finding",
            "-",
            "--stdin",
            "payload",
            "--actor",
            "ops",
        ]));
        assert_eq!(
            plan("sp", "incident", "-", &c).unwrap(),
            vec![Step::Tool {
                program: "incident.sh",
                args: v(&["file", "a finding", "-"]),
                stdin: Some("payload".into())
            }]
        );
        assert_eq!(
            plan("sp", "groom", "-", &call(&["sweep"], "groomer")).unwrap(),
            vec![tool("groomer", &["sweep"])]
        );
        assert_eq!(
            plan(
                "sp",
                "queue",
                "-",
                &call(&["eject", "sp-a1", "--red"], "czar")
            )
            .unwrap(),
            vec![tool("queue", &["eject", "sp-a1", "--red"])]
        );
        assert_eq!(
            plan(
                "sp",
                "strand",
                "-",
                &call(&["detect-livelocked"], "groomer")
            )
            .unwrap(),
            vec![tool("strand", &["detect-livelocked"])]
        );
        assert_eq!(
            plan("sp", "sop", "-", &call(&["show", "x"], "czar")).unwrap(),
            vec![tool("sop", &["show", "x"])]
        );
    }

    #[test_id(tob6541)]
    #[test]
    fn the_czar_may_collapse_a_duplicate_incident_and_a_builder_may_not() {
        assert!(permitted(
            &op_key("incident", &v(&["collapse", "sp-a1", "--of", "sp-b2"])),
            Some("czar")
        )
        .is_ok());
        assert!(permitted("incident collapse", Some("builder")).is_err());
        assert_eq!(
            plan(
                "sp",
                "incident",
                "-",
                &call(&["collapse", "sp-a1", "--of", "sp-b2"], "czar")
            )
            .unwrap(),
            vec![Step::Tool {
                program: "incident.sh",
                args: v(&["collapse", "sp-a1", "--of", "sp-b2"]),
                stdin: None
            }]
        );
    }

    #[test_id(t8sjacd)]
    #[test]
    fn fence_answers_like_czar_fence_sh() {
        assert_eq!(fence_answer("ci-red", Some("act")).0, 0);
        let (code, msg) = fence_answer("ci-red", None);
        assert_eq!(code, 1, "unreadable stage is shadow");
        assert!(msg.contains("SPIRA_CZAR_STAGE_CI_RED=act"), "{msg}");
        assert_eq!(fence_answer("ci-red", Some("loud")).0, 2);
        assert_eq!(fence_answer("../x", Some("act")).0, 2);
        assert_eq!(
            gate("fence", &v(&["ci-red", "--actor", "groomer"]))
                .unwrap_err()
                .0,
            REFUSED
        );
        assert!(gate("fence", &v(&["ci-red", "--actor", "czar"])).is_ok());
    }

    #[test_id(tyn5jnu)]
    #[test]
    fn census_takes_only_its_one_flag() {
        assert_eq!(
            plan("sp", "census", "-", &call(&["--with-suppressed"], "mimir")).unwrap(),
            vec![tool("census", &["--with-suppressed"])]
        );
        assert!(plan("sp", "census", "-", &call(&["run-events"], "mimir")).is_err());
    }

    #[test_id(t0d0nx4)]
    #[test]
    fn split_piece_never_reaches_bd_with_a_foreign_flag() {
        assert!(plan(
            "sp",
            "groom",
            "-",
            &call(
                &["split-piece", "sp-a1", "piece one", "-p", "2", "-t", "task"],
                "groomer"
            )
        )
        .is_ok());
        assert!(plan(
            "sp",
            "groom",
            "-",
            &call(
                &["split-piece", "sp-a1", "piece", "-C", "other/db"],
                "groomer"
            )
        )
        .is_err());
        assert!(plan(
            "sp",
            "groom",
            "-",
            &call(&["split-piece", "sp-a1", "a", "b"], "groomer")
        )
        .is_err());
        assert!(plan(
            "sp",
            "groom",
            "-",
            &call(&["split-piece", "nope"], "groomer")
        )
        .is_err());
    }
}
