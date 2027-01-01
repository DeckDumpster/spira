//! Shells to `bd` for the non-lifecycle half of the dwarf semantic layer (design §3.5):
//! titles, descriptions, dependencies, notes and filing stay bd's job (§3.3/3.4) — this
//! module never touches the control store. `SPIRA_DB` is declared config
//! (spira/conf.d), resolved from `$SPIRA_TOML` (one source of config, per Ryan 2026-10-05) —
//! never this process's own environment. The content door's reads are not here: they are SQL
//! (`content_sql`).

use crate::control::served::Host;
use crate::proc::Command;

use crate::content_sql::Bead;
use crate::content_sql::{self, Failure, Sql};

/// Pushes one bead-store call's count and duration, labelled by its bd verb (the first
/// non-flag word) and whether it succeeded; a failed push is counted, never raised.
fn verb_of<'a>(args: &[&'a str]) -> &'a str {
    args.iter()
        .find(|a| !a.starts_with('-'))
        .copied()
        .unwrap_or("unknown")
}

pub(crate) fn record_call(args: &[&str], started: std::time::Instant, ok: bool) {
    use spira_otel::metrics::{MetricsSink, Point};
    let Ok(endpoint) = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT") else {
        return;
    };
    let verb = verb_of(args);
    spira_lc::metrics_handoff::push(
        &MetricsSink::new(
            Some(&endpoint),
            "spira-lc",
            std::time::Duration::from_millis(250),
        ),
        &[
            Point::Count {
                name: "spira_bead_store_calls",
                value: 1,
            },
            Point::Seconds {
                name: "spira_bead_store_call_seconds",
                value: started.elapsed().as_secs_f64(),
            },
        ],
        &[("verb", verb), ("outcome", if ok { "ok" } else { "error" })],
    );
}

/// Every planning write this process makes moves the planning watermark once it has landed.
pub(crate) fn stamped<S: AsRef<str>, E>(
    host: &Host,
    args: &[S],
    res: Result<String, E>,
) -> Result<String, E> {
    if let (Ok(stdout), true) = (&res, spira_store::planning::is_planning_write(args)) {
        if let Some((bead, blocked_by)) = spira_store::planning::claim_input_change(args) {
            mark_rejudge(host, &bead, &blocked_by);
        }
        sync_claim_inputs(
            host,
            &spira_store::planning::claim_inputs_changed(args, stdout),
        );
        let ref_of = |id: &str| store(|sql, db| content_sql::external_ref(sql, db, id));
        crate::plan::stamp_after_write(host, touches_github(args, &ref_of));
    }
    res
}

/// Whether the intake is owed a wake for this write. An item that cannot be read is assumed to
/// be one of its own.
fn touches_github<S: AsRef<str>>(
    args: &[S],
    ref_of: &dyn Fn(&str) -> Result<Option<String>, String>,
) -> bool {
    use spira_store::planning::GithubTouch;
    match spira_store::planning::github_touch(args) {
        None => false,
        Some(GithubTouch::Certain) => true,
        Some(GithubTouch::IfReferenced(id)) => ref_of(&id).map_or(true, |r| {
            r.is_some_and(|r| r.starts_with("github:") || r.starts_with("github-untrusted:"))
        }),
    }
}

/// Marks the bead's readiness record for re-judgement before the write is reported done, so a
/// claim cannot act on a judgement the write has outdated. A failed mark is reported, never
/// raised: the write it follows has already landed.
fn mark_rejudge(host: &Host, bead: &str, blocked_by: &[String]) {
    if !host.declared() {
        return;
    }
    let mut argv = vec!["mark-rejudge".to_string(), bead.to_string()];
    if !blocked_by.is_empty() {
        argv.extend(["--blocked-by".to_string(), blocked_by.join(",")]);
    }
    let (code, out) = if crate::plan::serving() {
        crate::control::served::dispatch(host, &argv)
            .unwrap_or((2, "not a control-store verb".into()))
    } else {
        crate::client::try_socket(&argv)
            .or_else(|| crate::control::served::dispatch(host, &argv))
            .unwrap_or((2, "not a control-store verb".into()))
    };
    if code != 0 {
        eprintln!("spira-lc: the write to {bead} landed but its readiness was not marked for re-judgement: exit {code}: {out}");
    }
}

/// The control store as a machine, for a write made inside the process that holds it.
pub(crate) struct StoreMachine(pub Host);

impl crate::callers::Machine for StoreMachine {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        crate::control::served::dispatch(&self.0, args)
            .unwrap_or((2, "not a control-store verb".into()))
    }
}

/// Writes the claim inputs of `ids` onto their records once the write that changed them has
/// landed. A failure is reported with its repair, never raised.
fn sync_claim_inputs(host: &Host, ids: &[String]) {
    if ids.is_empty() || !host.declared() {
        return;
    }
    if crate::settle::has_settler() {
        crate::settle::sync_claims(
            ids,
            false,
            &mut StoreMachine(host.clone()),
            &mut LiveBd(host.clone()),
        );
        return;
    }
    let mut argv = vec![crate::claim_sync::VERB.to_string()];
    argv.extend(ids.iter().cloned());
    let direct = |argv: &[String]| {
        let ans = crate::claim_sync::run(
            &argv[1..],
            &mut StoreMachine(host.clone()),
            &mut LiveBd(host.clone()),
        );
        (ans.code, ans.stderr)
    };
    let (code, out) = if crate::plan::serving() {
        direct(&argv)
    } else {
        crate::client::try_socket(&argv).unwrap_or_else(|| direct(&argv))
    };
    if code != 0 {
        eprintln!("spira-lc: LIFECYCLE: {}; claim inputs not written; repair: spira-lc sync-claim-inputs {}", out.trim(), ids.join(" "));
    }
}

fn run_write(host: &Host, args: &[&str]) -> Result<String, String> {
    let owned: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    stamped(host, args, sql_only(&owned, None)).map_err(text_of_failure)
}

/// The one way a content write is made: the SQL writer. A store with no writer provisioned
/// refuses the write by the key that provisions it; lc-serve has no bd to fall back on.
fn sql_only(args: &[String], stdin: Option<&str>) -> Result<String, Failure> {
    if let Some(res) = sql_write(args, stdin) {
        return res;
    }
    if !crate::content_write::configured().map_err(Failure::Store)? {
        return Err(Failure::Store(no_writer(
            args.first().map(String::as_str).unwrap_or(""),
        )));
    }
    if let Some(arg) = crate::content_write::create_refusal(args) {
        return Err(Failure::Request(format!(
            "`bd create` is not served: {arg}"
        )));
    }
    Err(Failure::Request(format!(
        "`bd {}` is not a write the SQL writer serves",
        args.join(" ")
    )))
}

fn text_of_failure(f: Failure) -> String {
    f.text().to_string()
}

/// The refusal of a write to a store with no writer provisioned.
pub(crate) fn no_writer(verb: &str) -> String {
    format!("no content writer is provisioned: set spira.beads_sql_writer_password_file (refusing `bd {verb}`, which this process no longer forks)")
}

/// The write as one SQL transaction, when it is a verb the SQL writer serves and a writer is
/// provisioned; `None` otherwise.
fn sql_write(args: &[String], stdin: Option<&str>) -> Option<Result<String, Failure>> {
    let m = crate::content_write::Mutation::of(args, stdin)?;
    let started = std::time::Instant::now();
    let res = crate::content_write::run(&m)?;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    record_call(&words, started, res.is_ok());
    Some(res)
}

/// A write that is not a planning write: the watermark's own copy in bd's kv.
pub fn write_unstamped(args: &[&str]) -> Result<String, String> {
    let owned: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    sql_only(&owned, None).map_err(text_of_failure)
}

pub fn write(host: &Host, args: &[&str]) -> Result<String, String> {
    run_write(host, args)
}

/// A write with the request body (`note --stdin`, `create --body-file -`), stamped like every
/// planning write.
pub fn write_stdin(host: &Host, args: &[String], stdin: Option<&str>) -> Result<String, Failure> {
    stamped(host, args, sql_only(args, stdin))
}

/// A close whose bd call failed is still done when the bead reads closed afterwards: bd can
/// exit non-zero after the write committed.
fn settled(
    res: Result<(), String>,
    id: &str,
    still_open: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<(), String> {
    match res {
        Ok(()) => Ok(()),
        Err(e) => match still_open() {
            Ok(open) if !open.iter().any(|o| o == id) => Ok(()),
            _ => Err(e),
        },
    }
}

/// Runs `ask` on the content store's read-only connection.
pub(crate) fn store<T>(
    ask: impl FnOnce(&dyn Sql, &str) -> Result<T, Failure>,
) -> Result<T, String> {
    crate::content_sql::served()?
        .with(ask)
        .map_err(|f| f.text().to_string())
}

/// bd's kv value under `key`; `None` while unset.
pub fn kv_get(key: &str) -> Result<Option<String>, String> {
    store(|sql, db| content_sql::kv(sql, db, key))
}

const NO_SUCH: &str = "no issue found matching";

pub fn show(bead_id: &str) -> Result<String, String> {
    store(|sql, db| content_sql::show_text(sql, db, bead_id))?
        .ok_or_else(|| format!("{NO_SUCH} {bead_id:?}"))
}

fn bead(bead_id: &str) -> Result<Option<Bead>, String> {
    store(|sql, db| content_sql::bead(sql, db, bead_id))
}

pub fn metadata(bead_id: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    let found = bead(bead_id)?.ok_or_else(|| format!("{NO_SUCH} {bead_id:?}"))?;
    Ok(found
        .metadata
        .and_then(|m| m.as_object().cloned())
        .unwrap_or_default())
}

/// `bead_id`'s external reference; `Ok(None)` when it has none or the store holds no such bead.
pub fn external_ref_of(bead_id: &str) -> Result<Option<String>, String> {
    Ok(bead(bead_id)?
        .and_then(|b| b.external_ref)
        .filter(|r| !r.trim().is_empty()))
}

/// `bead_id`'s GitHub issue, when its external reference is one.
pub(crate) fn github_ref(bead_id: &str) -> Result<Option<String>, String> {
    Ok(external_ref_of(bead_id)?.filter(|r| r.starts_with("github:")))
}

/// The bound bead's own `repo:<name>` label, so `file-followup`/`split` never ask the
/// dwarf for a repo it could get wrong.
pub fn repo_label(bead_id: &str) -> Result<Option<String>, String> {
    Ok(labels(bead_id)?
        .iter()
        .find_map(|l| l.strip_prefix("repo:").map(str::to_string)))
}

/// `bead_id`'s title; `Ok(None)` when the store holds no such bead.
pub fn title(bead_id: &str) -> Result<Option<String>, String> {
    Ok(bead(bead_id)?.map(|b| b.title))
}

/// Every label on `bead_id`.
pub fn labels(bead_id: &str) -> Result<Vec<String>, String> {
    Ok(bead(bead_id)?.map(|b| b.labels).unwrap_or_default())
}

fn closed_of(found: Vec<Bead>) -> Vec<(String, String)> {
    found
        .into_iter()
        .filter(|b| b.status == "closed")
        .map(|b| (b.id, b.close_reason.unwrap_or_default()))
        .collect()
}

fn open_of(found: Vec<Bead>) -> Vec<String> {
    found
        .into_iter()
        .filter(|b| b.status != "closed")
        .map(|b| b.id)
        .collect()
}

fn is_external(b: &Bead) -> bool {
    b.external_ref
        .as_deref()
        .is_some_and(|r| !r.trim().is_empty())
}

/// The live [`crate::callers::Bd`]: reads from the content store, writes through the SQL writer.
pub(crate) struct LiveBd(pub Host);

impl crate::callers::Bd for LiveBd {
    fn planning_watermark(&mut self) -> Result<Option<u64>, String> {
        let held = kv_get(crate::skew::BD_KV_KEY)?;
        crate::skew::parse_kv(held.as_deref())
    }
    fn issue_type(&mut self, id: &str) -> Result<String, String> {
        bead(id)?
            .map(|b| b.issue_type)
            .ok_or_else(|| format!("bd show {id}: {NO_SUCH}"))
    }
    fn close(&mut self, id: &str, reason: &str) -> Result<(), String> {
        // --force: the lifecycle row is already terminal when `close` gets here, so the store
        // must follow it; a refused store close would leave the two disagreeing again.
        let res = run_write(&self.0, &["close", id, "--force", "--reason", reason]).map(|_| ());
        settled(res, id, || self.open_among(&[id.to_string()]))
    }
    fn closed(&mut self, ids: &[String]) -> Result<Vec<(String, String)>, String> {
        let found = store(|sql, db| content_sql::statuses(sql, db, ids))?;
        Ok(closed_of(found))
    }
    fn known(&mut self, ids: &[String]) -> Result<Vec<String>, String> {
        Ok(store(|sql, db| content_sql::statuses(sql, db, ids))?
            .into_iter()
            .map(|b| b.id)
            .collect())
    }
    fn open_among(&mut self, ids: &[String]) -> Result<Vec<String>, String> {
        Ok(open_of(store(|sql, db| {
            content_sql::statuses(sql, db, ids)
        })?))
    }
    fn work_beads(&mut self, id: &str) -> Result<Vec<String>, String> {
        Ok(labels(id)?
            .iter()
            .filter_map(|l| l.strip_prefix("work-bead:").map(str::to_string))
            .collect())
    }
    fn blocking_dependents(&mut self, id: &str) -> Result<Vec<String>, String> {
        let ids = store(|sql, db| content_sql::blocked_by(sql, db, id))?;
        if ids.is_empty() {
            return Ok(ids);
        }
        self.open_among(&ids)
    }
    fn claim_read(&mut self, id: &str) -> Result<Option<crate::claim_sync::ClaimRead>, String> {
        Ok(bead(id)?.map(|b| crate::claim_sync::ClaimRead {
            parent: b.parent,
            labels: b.labels,
            edges: b.dependencies,
        }))
    }
    fn external(&mut self, id: &str) -> Result<bool, String> {
        let b = bead(id)?.ok_or_else(|| format!("bd show {id}: {NO_SUCH}"))?;
        Ok(is_external(&b))
    }
    fn reopen(&mut self, id: &str) -> Result<(), String> {
        // The store follows the row the door just moved: open, unassigned, and no longer wearing
        // the submitted label (a legacy state label; best effort, it may not be there).
        run_write(
            &self.0,
            &["update", id, "--status", "open", "--assignee", ""],
        )
        .map(|_| ())?;
        if let Some(label) = spira_config::process::cfg("SPIRA_SUBMITTED_LABEL")
            .ok()
            .filter(|l| !l.is_empty())
        {
            let _ = run_write(&self.0, &["label", "remove", id, &label]);
        }
        Ok(())
    }
}

/// The writer this service records on the notes it writes itself.
pub const WRITER: &str = "spira-lc";

pub fn note(host: &Host, bead_id: &str, text: &str) -> Result<String, String> {
    run_write(host, &["note", bead_id, text, "--writer", WRITER])
}

/// What a filing says of its GitHub issue, as `bead.sh file`'s flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Issue<'a> {
    /// Nothing: right for any persona but Skuld.
    Unstated,
    Named(&'a str),
    Absent,
}

impl Issue<'_> {
    pub(crate) fn flags(&self) -> Vec<&str> {
        match *self {
            Issue::Unstated => vec![],
            Issue::Named(r) => vec!["--issue", r],
            Issue::Absent => vec!["--no-issue"],
        }
    }
}

/// Files through `spira/bead.sh`'s contract (the labelling rules `bd create` alone does not
/// enforce), with `--parent` set by this layer, never the caller — see bead.sh's own
/// `--parent` doc for why an inherited `branch:` label made splitting a bead a
/// two-step dance that this avoids by filing with the right labels from the start.
#[allow(clippy::too_many_arguments)]
pub fn file_child(
    title: &str,
    persona: &str,
    repo: &str,
    parent: Option<&str>,
    body: Option<&str>,
    contract_considered: Option<&str>,
    priority: Option<&str>,
    issue: Issue,
    came_from: Option<&str>,
    contract_fix: bool,
) -> Result<String, String> {
    file_child_via(
        ("bead.sh", FILING_SECS),
        &[],
        title,
        persona,
        repo,
        parent,
        body,
        contract_considered,
        priority,
        issue,
        came_from,
        contract_fix,
    )
}

/// A filing is a store write that queues behind a loaded host's other writes; five seconds
/// turned load into an answer with no reason.
const FILING_SECS: &str = "60";

fn failed(program: &str, secs: &str, args: &[&str], out: &std::process::Output) -> String {
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    match out.status.code() {
        Some(124) => format!("`{program} {}` timed out after {secs}s and may have applied; read the store before repeating it", args.join(" ")),
        _ if said.trim().is_empty() => format!("`{program} {}` failed ({}) and said nothing", args.join(" "), out.status),
        _ => said,
    }
}

#[allow(clippy::too_many_arguments)]
fn file_child_via(
    (program, secs): (&str, &str),
    flags: &[&str],
    title: &str,
    persona: &str,
    repo: &str,
    parent: Option<&str>,
    body: Option<&str>,
    contract_considered: Option<&str>,
    priority: Option<&str>,
    issue: Issue,
    came_from: Option<&str>,
    contract_fix: bool,
) -> Result<String, String> {
    let mut args = vec!["file", title, "--for", persona, "--repo", repo];
    args.extend(flags);
    args.extend(issue.flags());
    args.extend(contract_fix.then_some("--contract-fix"));
    if let Some(origin) = came_from {
        args.extend(["--came-from", origin]);
    }
    if let Some(priority) = priority {
        args.extend(["--priority", priority]);
    }
    if let Some(parent) = parent {
        args.extend(["--parent", parent]);
    }
    let mut cmd = crate::proc::bounded_for(program, secs)?;
    cmd.args(&args);
    if let Some(why) = contract_considered {
        cmd.env(bead::filing::CONTRACT_OVERRIDE_ENV, why);
    }
    let out = state_store::phases::child(program, || match body {
        None => cmd.output(),
        Some(b) => {
            use std::io::Write;
            cmd.args(["--body-file", "-"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            cmd.spawn().and_then(|mut child| {
                if let Some(mut w) = child.stdin.take() {
                    let _ = w.write_all(b.as_bytes());
                }
                child.wait_with_output()
            })
        }
    })
    .map_err(|e| format!("running {program}: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        return Err(failed(program, secs, &["file", title], &out));
    }
    Ok(stdout.trim().to_string())
}

fn bead_sh(args: &[&str]) -> Result<(), String> {
    bead_sh_via("bead.sh", FILING_SECS, args)
}

fn bead_sh_via(program: &str, secs: &str, args: &[&str]) -> Result<(), String> {
    let out = state_store::phases::child(program, || {
        crate::proc::bounded_for(program, secs)
            .map_err(std::io::Error::other)?
            .args(args)
            .output()
    })
    .map_err(|e| format!("running {program}: {e}"))?;
    if !out.status.success() {
        return Err(failed(program, secs, args, &out));
    }
    Ok(())
}

/// `bead.sh dep add <id> <depends-on>`: `id` is blocked until `depends-on` is closed.
pub fn add_blocker(id: &str, depends_on: &str) -> Result<(), String> {
    bead_sh(&["dep", "add", id, depends_on, "--type", "blocks"])
}

/// One `content` write answered in this process, through the guards the served door applies.
pub(crate) fn content_write(host: &Host, argv: &[&str], body: &str) -> Result<(), String> {
    let argv: Vec<String> = std::iter::once("content")
        .chain(argv.iter().copied())
        .map(str::to_string)
        .collect();
    let mut stdin = || Ok(body.to_string());
    let run_dir = || Err("a content write has no run directory".to_string());
    let ports = crate::composed::Ports {
        m: &mut StoreMachine(host.clone()),
        bd: &mut LiveBd(host.clone()),
        content: &crate::composed::LiveContent::nested(host.clone()),
        stdin: &mut stdin,
        run_dir: &run_dir,
        now: host.now(),
        caller: &std::collections::BTreeMap::new(),
    };
    let ans = crate::composed::run(&argv, ports);
    if ans.code != 0 {
        let text = if ans.stderr.trim().is_empty() {
            &ans.stdout
        } else {
            &ans.stderr
        };
        return Err(text.trim().to_string());
    }
    if !ans.stderr.trim().is_empty() {
        eprintln!("{}", ans.stderr.trim_end());
    }
    Ok(())
}

/// Pushes a count of `name`, labelled by `op`; a failed push is dropped.
pub fn record_event(name: &'static str, op: &str) {
    use spira_otel::metrics::{MetricsSink, Point};
    let Ok(endpoint) = spira_config::process::cfg("SPIRA_METRICS_ENDPOINT") else {
        return;
    };
    let sink = MetricsSink::new(
        Some(&endpoint),
        "spira-lc",
        std::time::Duration::from_millis(250),
    );
    spira_lc::metrics_handoff::push(&sink, &[Point::Count { name, value: 1 }], &[("op", op)]);
}

pub fn label_add(id: &str, label: &str) -> Result<(), String> {
    bead_sh(&["label", "add", id, label])
}

/// [`ask_operator`] with an escalation `--class`: without one mail refuses a question to
/// the operator.
pub fn ask_operator_classed(
    from: &str,
    subject: &str,
    default: &str,
    class: Option<&str>,
    bead_id: &str,
    body: &str,
) -> Result<String, String> {
    ask_operator_unsent(from, subject, default, class, bead_id, body).map_err(|u| u.said)
}

/// Why an ask was not sent: mail refused it as a repeat, which is an answer to the asker, or it
/// could not be filed.
pub struct Unsent {
    pub repeat: bool,
    pub said: String,
}

/// [`ask_operator_classed`], telling a repeat refusal from a failure to file by mail's exit.
pub fn ask_operator_unsent(
    from: &str,
    subject: &str,
    default: &str,
    class: Option<&str>,
    bead_id: &str,
    body: &str,
) -> Result<String, Unsent> {
    send_ask_unsent(&operator_argv(from, subject, default, class, bead_id), body)
}

/// A question about operating the loop: the Concierge's, so it carries no `--class`.
pub fn ask_concierge(
    from: &str,
    subject: &str,
    default: &str,
    bead_id: &str,
    body: &str,
) -> Result<String, String> {
    send_ask(&concierge_argv(from, subject, default, bead_id), body)
}

/// A report to the Concierge: it asks nothing.
pub fn note_concierge(from: &str, subject: &str, body: &str) -> Result<(), String> {
    let argv = [
        "send",
        "concierge",
        "--from",
        from,
        "--subject",
        subject,
        "--kind",
        "note",
    ]
    .map(String::from);
    send_ask(&argv, body).map(drop)
}

fn operator_argv(
    from: &str,
    subject: &str,
    default: &str,
    class: Option<&str>,
    bead_id: &str,
) -> Vec<String> {
    mail_argv("operator", from, subject, default, class, bead_id)
}

fn concierge_argv(from: &str, subject: &str, default: &str, bead_id: &str) -> Vec<String> {
    mail_argv("concierge", from, subject, default, None, bead_id)
}

fn mail_argv(
    mailbox: &str,
    from: &str,
    subject: &str,
    default: &str,
    class: Option<&str>,
    bead_id: &str,
) -> Vec<String> {
    let mut argv = [
        "send",
        mailbox,
        "--from",
        from,
        "--subject",
        subject,
        "--kind",
        "question",
        "--default",
        default,
        "--bead",
        bead_id,
    ]
    .map(String::from)
    .to_vec();
    if let Some(c) = class {
        argv.extend(["--class", c].map(String::from));
    }
    argv
}

fn send_ask(argv: &[String], body: &str) -> Result<String, String> {
    send_ask_unsent(argv, body).map_err(|u| u.said)
}

fn send_ask_unsent(argv: &[String], body: &str) -> Result<String, Unsent> {
    let mail_sh = std::env::var("SPIRA_MAIL_SH").unwrap_or_else(|_| "mail".to_string());
    ask_via_unsent((&mail_sh, FILING_SECS), argv, body)
}

fn ask_via_unsent(
    (mail_sh, secs): (&str, &str),
    argv: &[String],
    body: &str,
) -> Result<String, Unsent> {
    let failed = |said: String| Unsent {
        repeat: false,
        said,
    };
    let mut cmd = crate::proc::bounded_for(mail_sh, secs).map_err(failed)?;
    cmd.args(argv);
    use std::io::Write;
    let out = state_store::phases::child(mail_sh, || {
        let mut child = cmd
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("running {mail_sh}: {e}"))?;
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(body.as_bytes())
            .map_err(|e| format!("writing to {mail_sh}: {e}"))?;
        child
            .wait_with_output()
            .map_err(|e| format!("waiting on {mail_sh}: {e}"))
    })
    .map_err(failed)?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() {
        return Err(Unsent {
            repeat: out.status.code() == Some(i32::from(mail::repeat::REFUSED_EXIT)),
            said: format!("{stdout}{}", String::from_utf8_lossy(&out.stderr)),
        });
    }
    Ok(format!("{stdout}{}", String::from_utf8_lossy(&out.stderr)))
}

/// A content write in bd's argv with `stdin` piped in when given: the lane verbs' one door.
pub fn run_stdin(host: &Host, args: &[String], stdin: Option<&str>) -> Result<String, String> {
    write_stdin(host, args, stdin).map_err(text_of_failure)
}

/// A harness tool by bare name on the launcher's PATH (sp-gypjk), run under `timeout` with
/// the caller's persona as `SPIRA_RUNE`; the
/// broker's own identity is never the persona that asked. Returns the tool's own exit code
/// (stdout; stdout plus stderr when it failed).
pub fn tool(
    program: &str,
    args: &[String],
    stdin: Option<&str>,
    actor: &str,
    secs: u64,
) -> (i32, String) {
    tool_env(program, args, stdin, actor, secs, &[])
}

/// [`tool`], with `env` set on the child as well.
pub fn tool_env(
    program: &str,
    args: &[String],
    stdin: Option<&str>,
    actor: &str,
    secs: u64,
    env: &[(&str, &str)],
) -> (i32, String) {
    let exe = match resolve_tool(program) {
        Ok(p) => p,
        Err(e) => return (2, e),
    };
    let mut cmd = match crate::proc::command("timeout") {
        Ok(c) => c,
        Err(e) => return (2, e),
    };
    cmd.arg(secs.to_string())
        .arg(&exe)
        .args(args)
        .env("SPIRA_RUNE", actor);
    for (k, v) in env {
        cmd.env(k, v);
    }
    spawn(cmd, stdin, program)
}

/// [`tool_env`] for a tool whose stderr is part of its answer even on success (mail's
/// "routed to the concierge" notice): nothing it says is dropped.
pub fn tool_env_noisy(
    program: &str,
    args: &[String],
    stdin: Option<&str>,
    actor: &str,
    secs: u64,
    env: &[(&str, &str)],
) -> (i32, String) {
    let exe = match resolve_tool(program) {
        Ok(p) => p,
        Err(e) => return (2, e),
    };
    let mut cmd = match crate::proc::command("timeout") {
        Ok(c) => c,
        Err(e) => return (2, e),
    };
    cmd.arg(secs.to_string())
        .arg(&exe)
        .args(args)
        .env("SPIRA_RUNE", actor);
    for (k, v) in env {
        cmd.env(k, v);
    }
    spawn_with(cmd, stdin, program, true)
}

/// [`tool`] for a third-party program the operator may name: a bare name is found on `PATH`.
pub fn third_party(program: &str, args: &[String], secs: u64) -> (i32, String) {
    let mut cmd = match crate::proc::command("timeout") {
        Ok(c) => c,
        Err(e) => return (2, e),
    };
    cmd.arg(secs.to_string()).arg(program).args(args);
    spawn(cmd, None, program)
}

/// A bare tool name is the declared release's (`$SPIRA_RELEASE`); a path is taken as given.
/// Never a `PATH` search or the directory this broker happens to run from.
fn resolve_tool(program: &str) -> Result<String, String> {
    if program.contains('/') {
        return Ok(program.to_string());
    }
    spira_config::release_env::tool(program).map_err(|e| format!("running {program}: {e}"))
}

fn spawn(cmd: Command, stdin: Option<&str>, what: &str) -> (i32, String) {
    spawn_with(cmd, stdin, what, false)
}

/// A socket-activated broker holds these for its own listener; `podman run` reads `LISTEN_FDS`
/// and preserves fds the child never had, which breaks its libpod database mid-run.
const ACTIVATION_ENV: [&str; 4] = [
    "LISTEN_FDS",
    "LISTEN_PID",
    "LISTEN_FDNAMES",
    "LISTEN_PIDFDID",
];

fn spawn_with(
    mut cmd: Command,
    stdin: Option<&str>,
    what: &str,
    keep_stderr: bool,
) -> (i32, String) {
    use std::process::Stdio;
    for k in ACTIVATION_ENV {
        cmd.env_remove(k);
    }
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    state_store::phases::child(what, || wait_for(cmd, stdin, what, keep_stderr))
}

fn wait_for(mut cmd: Command, stdin: Option<&str>, what: &str, keep_stderr: bool) -> (i32, String) {
    use std::io::Write;
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (2, format!("running {what}: {e}")),
    };
    if let Some(text) = stdin {
        if let Some(mut pipe) = child.stdin.take() {
            if let Err(e) = pipe.write_all(text.as_bytes()) {
                return (2, format!("writing to {what}: {e}"));
            }
        }
    }
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => return (2, format!("waiting on {what}: {e}")),
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    match out.status.code() {
        Some(0) if keep_stderr => (
            0,
            format!("{stdout}{}", String::from_utf8_lossy(&out.stderr)),
        ),
        Some(0) => (0, stdout),
        Some(c) => (
            c,
            format!("{stdout}{}", String::from_utf8_lossy(&out.stderr)),
        ),
        None => (
            2,
            format!(
                "{what} was killed by a signal: {stdout}{}",
                String::from_utf8_lossy(&out.stderr)
            ),
        ),
    }
}

#[cfg(test)]
mod settled_tests {
    use super::*;

    #[test_id(ttyqon3)]
    #[test]
    fn a_failed_close_of_a_bead_that_reads_closed_is_done() {
        assert!(settled(Err("context canceled".into()), "sp-a", || Ok(vec![])).is_ok());
    }

    #[test_id(t3acaqg)]
    #[test]
    fn a_failed_close_of_a_bead_still_open_or_unreadable_stays_failed() {
        assert_eq!(
            settled(Err("boom".into()), "sp-a", || Ok(vec!["sp-a".into()])),
            Err("boom".into())
        );
        assert_eq!(
            settled(Err("boom".into()), "sp-a", || Err("down".into())),
            Err("boom".into())
        );
    }

    #[test_id(tlzwbse)]
    #[test]
    fn a_successful_close_is_never_reread() {
        assert!(settled(Ok(()), "sp-a", || panic!("must not read")).is_ok());
    }
}

#[cfg(test)]
mod verb_tests {
    use super::verb_of;

    #[test_id(trzfft8)]
    #[test]
    fn the_verb_is_the_first_word_that_is_not_a_flag() {
        assert_eq!(verb_of(&["--json", "show", "sp-1"]), "show");
        assert_eq!(verb_of(&["update", "sp-1"]), "update");
        assert_eq!(verb_of(&["--version"]), "unknown");
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    #[test_id(tfiwsml)]
    #[test]
    fn a_path_is_never_searched() {
        assert_eq!(resolve_tool("x/y").unwrap(), "x/y");
    }
}

#[cfg(test)]
mod ask_argv_tests {
    use super::{concierge_argv, operator_argv};

    #[test_id(tkllpyu)]
    #[test]
    fn a_concierge_ask_declares_no_class_and_an_operator_ask_keeps_its_own() {
        let ask = concierge_argv("builder <builder@spira>", "topic", "relabel", "sp-a");
        assert_eq!(ask[..2], ["send", "concierge"]);
        assert!(!ask.iter().any(|a| a == "--class"), "{ask:?}");
        assert_eq!(
            operator_argv("f", "s", "d", Some("policy"), "sp-a"),
            [
                "send",
                "operator",
                "--from",
                "f",
                "--subject",
                "s",
                "--kind",
                "question",
                "--default",
                "d",
                "--bead",
                "sp-a",
                "--class",
                "policy"
            ]
        );
    }
}

#[cfg(test)]
mod filing_tests {
    use super::*;

    fn slow_bead_sh(dir: &std::path::Path) -> String {
        let p = dir.join("bead.sh");
        testkit::write_exe(&p, "#!/bin/sh\nsleep 5\n");
        p.to_string_lossy().into_owned()
    }

    #[test_id(tlb0cuk)]
    #[test]
    fn a_filing_that_outlives_its_deadline_names_the_call_that_timed_out() {
        let dir = testkit::TempDir::new("filing");
        let prog = slow_bead_sh(dir.path());
        let err = file_child_via(
            (&prog, "0.2"),
            &[],
            "t",
            "builder",
            "r",
            Some("sp-x"),
            None,
            None,
            None,
            Issue::Unstated,
            None,
            false,
        )
        .unwrap_err();
        assert!(
            err.contains("bead.sh file") && err.contains("timed out"),
            "reason names the call: {err:?}"
        );
    }

    #[test_id(tht9rin)]
    #[test]
    fn a_filing_carries_the_considered_reason_to_bead_sh_and_none_when_not_given() {
        let _env = testkit::env(&[("BEAD_CONTRACT_CONSIDERED", None)]);
        let dir = testkit::TempDir::new("filing-env");
        let p = dir.path().join("bead.sh");
        testkit::write_exe(
            &p,
            "#!/bin/sh\necho \"[${BEAD_CONTRACT_CONSIDERED-unset}]\"\n",
        );
        let prog = p.to_string_lossy().into_owned();
        let said = file_child_via(
            (&prog, "5"),
            &[],
            "t",
            "builder",
            "r",
            None,
            None,
            Some("a defect against an unready repo"),
            None,
            Issue::Unstated,
            None,
            false,
        )
        .unwrap();
        assert_eq!(said, "[a defect against an unready repo]");
        assert_eq!(
            file_child_via(
                (&prog, "5"),
                &[],
                "t",
                "builder",
                "r",
                None,
                None,
                None,
                None,
                Issue::Unstated,
                None,
                false
            )
            .unwrap(),
            "[unset]"
        );
    }

    #[test_id(tx2m8vd)]
    #[test]
    fn a_filing_names_the_item_it_came_from_to_bead_sh_only_when_given() {
        let dir = testkit::TempDir::new("filing-came-from");
        let p = dir.path().join("bead.sh");
        testkit::write_exe(&p, "#!/bin/sh\necho \"$@\"\n");
        let prog = p.to_string_lossy().into_owned();
        let said = file_child_via(
            (&prog, "5"),
            &[],
            "t",
            "builder",
            "r",
            None,
            None,
            None,
            None,
            Issue::Unstated,
            Some("sp-b0"),
            false,
        )
        .unwrap();
        assert!(said.contains("--came-from sp-b0"), "{said}");
        let said = file_child_via(
            (&prog, "5"),
            &[],
            "t",
            "builder",
            "r",
            None,
            None,
            None,
            None,
            Issue::Unstated,
            None,
            false,
        )
        .unwrap();
        assert!(!said.contains("--came-from"), "{said}");
    }

    #[test_id(tuq9r4u)]
    #[test]
    fn a_label_or_dependency_call_that_outlives_its_deadline_names_itself() {
        let dir = testkit::TempDir::new("filing-dep");
        let prog = slow_bead_sh(dir.path());
        let err = bead_sh_via(&prog, "0.2", &["label", "add", "sp-x", "split"]).unwrap_err();
        assert!(
            err.contains("label add sp-x split") && err.contains("timed out"),
            "{err:?}"
        );
    }

    #[test_id(tbubnvk)]
    #[test]
    fn an_ask_whose_mail_prints_a_refused_edge_notice_is_delivered() {
        let dir = testkit::TempDir::new("ask-slow-mail");
        let argv = operator_argv(
            "dwarf <dwarf@spira>",
            "Retire as superseded by sp-b?",
            "supersede",
            Some("policy"),
            "sp-a",
        );
        let mail = |name: &str, tail: &str| {
            let p = dir.path().join(name);
            testkit::write_exe(&p, &format!("#!/bin/sh\ncat >/dev/null\n{tail}"));
            p.to_string_lossy().into_owned()
        };
        let noisy = mail(
            "noisy",
            "echo 'mail: blocking edge refused — wiring relates_to instead' >&2\n",
        );
        let r = ask_via_unsent((&noisy, "60"), &argv, "## Question\nq\n").map_err(|u| u.said);
        assert!(
            r.is_ok(),
            "a mail that finished was read as undelivered: {r:?}"
        );
    }

    #[test_id(tak9f3x)]
    #[test]
    fn what_mail_prints_beside_a_delivered_ask_reaches_the_asker() {
        let dir = testkit::TempDir::new("ask-stderr-mail");
        let p = dir.path().join("mail");
        testkit::write_exe(&p, "#!/bin/sh\ncat >/dev/null\necho 'law-found-one' >&2\necho 'mail send: sent m1 to operator'\n");
        let prog = p.to_string_lossy().into_owned();
        let said = ask_via_unsent((&prog, "5"), &[], "## Question\nq\n")
            .map_err(|u| u.said)
            .unwrap();
        assert!(
            said.contains("law-found-one") && said.contains("sent m1"),
            "{said}"
        );
    }

    #[test_id(t72boqm)]
    #[test]
    fn a_filing_waits_longer_than_the_plain_call_deadline() {
        let filing: u64 = FILING_SECS.parse().unwrap();
        let plain: u64 = spira_config::bounded::CALL_TIMEOUT_SECS.parse().unwrap();
        assert!(filing > plain);
    }
}

#[cfg(test)]
mod store_read_tests {
    use super::*;

    fn row(id: &str, status: &str, reason: Option<&str>) -> Bead {
        Bead {
            id: id.into(),
            status: status.into(),
            close_reason: reason.map(str::to_string),
            ..Bead::default()
        }
    }

    #[test_id(td6zz6a)]
    #[test]
    fn closed_rows_carry_their_reason_and_open_ones_are_every_other_status() {
        let found = vec![
            row("sp-a", "closed", Some("done")),
            row("sp-b", "in_progress", None),
            row("sp-c", "closed", None),
        ];
        assert_eq!(
            closed_of(found.clone()),
            [
                ("sp-a".to_string(), "done".to_string()),
                ("sp-c".to_string(), String::new())
            ]
        );
        assert_eq!(open_of(found), ["sp-b"]);
    }

    #[test_id(telza67)]
    #[test]
    fn a_blank_external_ref_is_not_external() {
        let b = |r: Option<&str>| Bead {
            external_ref: r.map(str::to_string),
            ..Bead::default()
        };
        assert!(is_external(&b(Some("github:o/r#4"))));
        assert!(!is_external(&b(Some("  "))) && !is_external(&b(None)));
    }
}

#[cfg(test)]
mod no_read_fork_tests {
    #[test_id(tehztx6)]
    #[test]
    fn this_module_forks_bd_for_no_read_verb() {
        let code = include_str!("bd.rs").split("#[cfg(test)]").next().unwrap();
        let code = testkit::unwrapped_source(code);
        let planted = testkit::unwrapped_source("x(&[\n    \"dep\",\n    \"list\",\n])");
        assert!(planted.contains("\"dep\",\"list\""));
        for read in [
            "\"show\"",
            "\"list\"",
            "\"kv\"",
            "\"dep\",\"list\"",
            "fnrun(",
        ] {
            assert!(!code.contains(read), "bd.rs forks bd for {read}");
        }
    }
}

#[cfg(test)]
mod child_phase_tests {
    use super::*;

    #[test_id(tt6csjx)]
    #[test]
    fn a_brokered_tool_is_one_child_named_by_its_program() {
        let dir = testkit::TempDir::new("bd-child-phase");
        let stub = dir.join("testenv");
        testkit::write_exe(&stub, "#!/bin/sh\necho ran\n");
        let rec = std::sync::Arc::new(state_store::phases::Recorder::default());
        state_store::phases::track(rec.clone());
        let (code, out) = tool(stub.to_str().unwrap(), &[], None, "builder", 10);
        state_store::phases::untrack();
        assert_eq!((code, out.trim()), (0, "ran"));
        let s = rec.snapshot();
        assert_eq!((s.children, s.programs), (1, vec!["testenv".to_string()]));
    }
}

#[cfg(test)]
mod github_wake_tests {
    use super::touches_github;

    #[test_id(tv8h3nq)]
    #[test]
    fn a_label_or_close_wakes_the_intake_only_for_an_item_that_has_or_may_have_a_github_reference()
    {
        let touched = |read: Result<Option<&str>, &str>| {
            touches_github(&["close", "sp-a"], &|id| {
                assert_eq!(id, "sp-a");
                read.map(|r| r.map(String::from)).map_err(String::from)
            })
        };
        assert!(touched(Ok(Some("github:o/r#1"))));
        assert!(touched(Ok(Some("github-untrusted:o/r#1"))));
        assert!(touched(Err("unreadable")));
        assert!(!touched(Ok(Some("basefail:r:s"))));
        assert!(!touched(Ok(None)));
        let unread = |_: &str| -> Result<Option<String>, String> { panic!("no read is owed") };
        assert!(!touches_github(&["note", "sp-a", "x"], &unread));
    }
}
