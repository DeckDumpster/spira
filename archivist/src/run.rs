//! Orchestration: `sweep`, `list`, `now`, `mark`, `state`, `record`, `digest-send`, and
//! the one-session `archive()` they all bottom out in. Composes the pure modules
//! ([`crate::state`], [`crate::candidates`], [`crate::digest`], [`crate::prompt`]) with
//! the impure boundary ([`crate::seam::Seam`], [`crate::lock`], and plain `std::fs` for
//! this crate's own private state files, which no other script reads or writes).

use std::path::{Path, PathBuf};

use crate::brain;
use crate::candidates::{self, Candidate};
use crate::config::Env;
use crate::covered;
use crate::lock::{self, Acquire};
use crate::prompt;
use crate::seam::{AgentSpec, Seam};
use crate::state::{self, State, ARC_RC_CAPACITY};
use crate::transcripts;

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `date -u +%Y-%m-%dT%H:%M:%SZ` — lib.sh's `log()` timestamp, without a date library.
pub fn utc_now() -> String {
    let epoch = now_epoch();
    let days = epoch.div_euclid(86_400);
    let s = epoch.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", s / 3600, (s % 3600) / 60, s % 60)
}

/// lib.sh's `log`: `<ts> spira: <msg>` on stdout.
pub fn log(msg: &str) -> String {
    let line = format!("{} spira: {msg}", utc_now());
    println!("{line}");
    line
}

/// The covered cursor, raw — `None` if the file is absent; may hold a non-numeric
/// sentinel (`-`/`?`) if a prior meter read was unreadable. Callers coerce it through
/// [`numeric_logged`], which is where `arc_numeric`'s log line lives.
fn covered_raw(arc: &Path, sid: &str) -> Option<String> {
    let text = std::fs::read_to_string(arc.join(format!("{sid}.covered"))).ok()?;
    state::key(&text, "turn")
}

fn set_covered(arc: &Path, sid: &str, turn: u64) -> std::io::Result<()> {
    std::fs::create_dir_all(arc)?;
    let tmp = arc.join(format!(".{sid}.covered.{}", std::process::id()));
    std::fs::write(&tmp, format!("turn={turn}\n"))?;
    std::fs::rename(&tmp, arc.join(format!("{sid}.covered")))
}

fn filed_path(arc: &Path, sid: &str) -> PathBuf {
    arc.join(format!("{sid}.filed"))
}

fn filed_keys(arc: &Path, sid: &str) -> Vec<String> {
    std::fs::read_to_string(filed_path(arc, sid)).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default()
}

/// `archivist claim <session> <key>` — take the right to file one item. `Ok(true)`: the key
/// was new and is now recorded, so file it; `Ok(false)`: an earlier run already did.
pub fn claim(arc: &Path, sid: &str, key: &str) -> Result<bool, String> {
    let key = key.trim();
    if key.is_empty() || key.contains('\n') {
        return Err("claim needs a one-line key naming the item's source span".into());
    }
    std::fs::create_dir_all(arc).map_err(|e| e.to_string())?;
    let _g = lock::wait_lock(&arc.join(format!("{sid}.filed.lock")));
    if filed_keys(arc, sid).iter().any(|k| k == key) {
        return Ok(false);
    }
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(filed_path(arc, sid)).map_err(|e| e.to_string())?;
    writeln!(f, "{key}").map_err(|e| e.to_string())?;
    Ok(true)
}

pub struct AskQuery<'a> {
    pub question: &'a str,
    pub beads: &'a [String],
}

pub enum AskClaim {
    File,
    AlreadyFiled,
    Held(String),
}

impl AskClaim {
    /// The `claim --ask` exit status: 0 file it, 3 this key already claimed, 4 already held.
    pub fn exit_code(&self) -> i32 {
        match self {
            AskClaim::File => 0,
            AskClaim::AlreadyFiled => 3,
            AskClaim::Held(_) => 4,
        }
    }
}

/// `archivist claim <session> <key> --ask <question>` — the claim, refused when the question
/// is already held. The key is still recorded, so a rerun
/// does not ask again. An unreadable transcript is not evidence of anything; only the open
/// asks are then consulted.
pub fn claim_ask(
    arc: &Path,
    sid: &str,
    key: &str,
    ask: &AskQuery,
    open_asks_json: &str,
    transcript: Option<&Path>,
    now: i64,
) -> Result<AskClaim, String> {
    if !claim(arc, sid, key)? {
        return Ok(AskClaim::AlreadyFiled);
    }
    let asks = covered::open_asks(open_asks_json);
    if let Some(id) = covered::held_by_open_ask(ask.question, ask.beads, &asks) {
        return Ok(AskClaim::Held(format!("{id} is already open")));
    }
    let text = transcript.and_then(|t| std::fs::read_to_string(t).ok()).unwrap_or_default();
    match covered::covered_by_transcript(ask.question, &text, now) {
        Some(why) => Ok(AskClaim::Held(why)),
        None => Ok(AskClaim::File),
    }
}

/// `archivist progress <session> <turn>` — everything up to `turn` is handled; the covered
/// mark only moves forward, and never past the turn this run read.
pub fn progress(arc: &Path, sid: &str, turn: u64) -> Result<(), String> {
    let at: u64 = state::read_state_key(arc, sid, "at_turn")
        .ok_or_else(|| format!("no archivist run in progress for {sid} — nothing to advance"))?
        .parse()
        .unwrap_or(0);
    let prior = state::numeric_or_zero(covered_raw(arc, sid).as_deref()).0;
    let next = turn.min(at).max(prior);
    if next == prior && covered_raw(arc, sid).is_some() {
        return Ok(());
    }
    set_covered(arc, sid, next).map_err(|e| e.to_string())
}

/// `arc_numeric`: coerce a meter or cursor value to a non-negative integer, LOGGING the
/// coercion — the established "unreadable" sentinel in this codebase is `-` or `?`, and a
/// sweep that silently treated one as 0 would be indistinguishable from one that read a
/// real 0, which is exactly the ambiguity this log line exists to remove.
fn numeric_logged(v: Option<&str>, context: &str) -> u64 {
    let (n, note) = numeric_noted(v, context);
    if let Some(note) = note {
        log(&note);
    }
    n
}

fn numeric_noted(v: Option<&str>, context: &str) -> (u64, Option<String>) {
    let (n, ok) = state::numeric_or_zero(v);
    let note = (!ok).then(|| {
        format!(
            "archivist: {context} is '{}' — treating as 0 (not covered)",
            v.filter(|s| !s.is_empty()).unwrap_or("(empty)")
        )
    });
    (n, note)
}

/// What came before this transcript, as a hint for the agent — never a dependency: a
/// session cleared minutes ago may not be indexed yet, in which case this reads as a
/// chain of one.
fn lineage_brief(seam: &dyn Seam, sid: &str, tp: &str) -> String {
    let rows = seam.archive_lineage(sid);
    let mut lines = Vec::new();
    for line in rows.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(source) = v.get("source").and_then(|s| s.as_str()) else { continue };
        if source == tp {
            continue;
        }
        let turns = v.get("turns").map(|t| t.to_string()).unwrap_or_else(|| "null".into());
        let last_ts = v.get("last_ts").and_then(|s| s.as_str()).unwrap_or("null").to_string();
        lines.push(format!("    {source}  ({turns} turns, up to {last_ts})"));
    }
    if lines.is_empty() {
        "A chain of one — nothing earlier belongs to this conversation, or the archive has\nnot indexed it yet.".to_string()
    } else {
        format!(
            "This session is a continuation. Earlier transcripts in the same conversation,\noldest first:\n\n{}\n\nThey were swept when they were live, so read one only to resolve something the\ncurrent transcript refers to and does not contain.",
            lines.join("\n")
        )
    }
}

/// One archive run, mirroring `archivist.sh archive()`. `wait`: the archivist-wide lock
/// blocks rather than skips (the manual `now` path; an operator told "busy" would just
/// run it again in a loop). [`prepare`], the session, [`commit_after`] and [`settle`] in turn;
/// the scheduler's `persona.archivist` task runs the same four as separate steps.
#[allow(clippy::too_many_arguments)]
pub fn archive(seam: &dyn Seam, cfg: &Env, arc: &Path, sid: &str, tp: &Path, at: u64, ctx: &str, why: &str, wait: bool) -> i32 {
    let p = match prepare(seam, cfg, arc, sid, tp, at, ctx, why, wait) {
        Ok(p) => p,
        Err(rc) => return rc,
    };
    let spec = AgentSpec {
        agent_bin: &cfg.agent,
        timeout_secs: p.timeout_secs,
        system_flag: "--system-prompt-file",
        sysfile: &p.sysfile,
        model: &cfg.model,
        wiki_dir: cfg.wiki.as_deref(),
        task_stdin: &p.task,
        logfile: &p.logf,
        cwd: &arc.join("cwd"),
        mail_from: MAIL_FROM,
        claude_config_dir: cfg.claude_config_dir.as_deref(),
    };
    let rc = seam.run_agent(&spec);
    let committed = commit_after(cfg, sid, p.before);
    let outcome = Outcome::of(rc, &committed);
    settle(seam, cfg, arc, sid, at, outcome, &p.logf, true)
}

/// The `SPIRA_MAIL_FROM` an archivist session sends as.
pub const MAIL_FROM: &str = "Archivist <archivist@spira>";

/// What [`prepare`] leaves for the session: its two brief files, its log, its task text, its
/// timeout, the wiki as it stood before, and the locks it holds while they are held.
pub struct Prepared {
    pub sysfile: PathBuf,
    pub taskfile: PathBuf,
    pub task: String,
    pub logf: PathBuf,
    pub timeout_secs: u64,
    pub timeout_count: u32,
    pub before: Option<Result<brain::Snapshot, String>>,
    pub guards: Vec<lock::Guard>,
    pub live: Option<state::LiveMarker>,
}

/// Everything before the session: both locks (Err 75 when either is held), the state
/// `sweeping`, the prompt from `runes/archivist.md` (Err 1 when it is missing), the two brief
/// files and the wiki's snapshot.
#[allow(clippy::too_many_arguments)]
pub fn prepare(seam: &dyn Seam, cfg: &Env, arc: &Path, sid: &str, tp: &Path, at: u64, ctx: &str, why: &str, wait: bool) -> Result<Prepared, i32> {
    let from = numeric_logged(covered_raw(arc, sid).as_deref(), &format!("session {sid} prior cursor"));
    let tc_file = arc.join(format!("{sid}.timeout_count"));
    let tc: u32 = std::fs::read_to_string(&tc_file).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let effective_timeout = cfg.timeout * (tc as u64 + 1);

    let prompt_file = Path::new(&cfg.runes).join("archivist.md");
    let Ok(template) = std::fs::read_to_string(&prompt_file) else {
        log(&format!("archivist: no prompt at {}", prompt_file.display()));
        return Err(1);
    };
    let _ = std::fs::create_dir_all(arc.join("cwd"));

    let wide_path = arc.join("archivist.lock");
    let wide = match if wait { lock::wait_lock(&wide_path) } else { lock::try_lock(&wide_path) } {
        Acquire::Held(g) => g,
        _ => {
            log(&format!(
                "archivist: {sid} {}",
                if wait { "could not take the archivist-wide lock" } else { "skipped — another archive is already running" }
            ));
            return Err(75);
        }
    };
    let session_path = arc.join(format!("{sid}.lock"));
    let session = match lock::try_lock(&session_path) {
        Acquire::Held(g) => g,
        _ => {
            log(&format!("archivist: {sid} is already being archived"));
            return Err(75);
        }
    };

    let _ = state::write_state(arc, sid, State::Sweeping, at, 0);
    let live = transcripts::is_live(tp, cfg.idle, now_epoch()).then(|| state::LiveMarker::set(arc, sid));

    let lineage = lineage_brief(seam, sid, &tp.to_string_lossy());
    let wiki_text = match cfg.wiki.as_deref().filter(|w| !w.is_empty()) {
        Some(w) => format!(
            "Craft knowledge — how a tool really behaves, which approach failed and why, the\nshape of a recurring hazard — goes on a page under `{w}`, not into a bead.\nAppend to the page it belongs on; create one only if none fits."
        ),
        None => "There is no wiki configured on this installation, so craft knowledge has nowhere\nbetter to go than an insight. Record it as one and say in the body that it wants a\nhome.".to_string(),
    };
    let filed = filed_keys(arc, sid);
    let filed_text = if filed.is_empty() {
        "Nothing has been filed from this session yet.".to_string()
    } else {
        format!("An earlier run already filed these; `archivist claim` refuses them again:\n\n{}", filed.iter().map(|k| format!("    {k}")).collect::<Vec<_>>().join("\n"))
    };
    let sessions = Path::new(&cfg.token_projects).with_file_name("sessions");
    let liveness = if covered::session_is_live(&sessions, Path::new(system_paths::PROC), sid) {
        "LIVE: a client process holds this session right now. It has not been cleared and may still answer or file the things you find; never describe it as cleared."
    } else {
        "not live: no client process holds this session."
    };
    let tp_disp = tp.to_string_lossy().into_owned();
    let at_s = at.to_string();
    let from_s = from.to_string();
    let prompt = prompt::substitute(
        &template,
        &[
            ("TRANSCRIPT", tp_disp.as_str()),
            ("SESSION", sid),
            ("DB", cfg.db.as_str()),
            ("CTX", ctx),
            ("TURNS", at_s.as_str()),
            ("FROM_TURN", from_s.as_str()),
            ("WHY", why),
            ("LINEAGE", lineage.as_str()),
            ("ARCHIVIST", "archivist"),
            // `work ask` through the spira-lc broker, never `mail` itself: the model reaches
            // nothing that calls bd (sp-st0mm).
            ("NOTIFY", "work ask"),
            ("WIKI", wiki_text.as_str()),
            ("FILED", filed_text.as_str()),
            ("LIVENESS", liveness),
        ],
    );

    let logf = Path::new(&cfg.run).join(format!("archivist-{sid}.log"));
    log(&format!("archivist: {sid} — {why} (ctx {ctx}, turn {at}) -> {}", logf.display()));

    let (sysfile_contents, taskfile_contents) = prompt::system_prompt_split("", &prompt);
    let sysfile = Path::new(&cfg.run).join(format!("archivist-{sid}.system.md"));
    let taskfile = Path::new(&cfg.run).join(format!("archivist-{sid}.task.md"));
    let _ = std::fs::write(&sysfile, &sysfile_contents);
    let _ = std::fs::write(&taskfile, &taskfile_contents);
    let before = cfg.wiki.as_deref().filter(|w| !w.is_empty()).map(|w| brain::snapshot(Path::new(w)));
    Ok(Prepared { sysfile, taskfile, task: taskfile_contents, logf, timeout_secs: effective_timeout, timeout_count: tc, before, guards: vec![wide, session], live })
}

/// The agent's arguments for a session, without the program: what `RealSeam::run_agent`
/// passes after `timeout <secs> <agent>`.
pub fn agent_args(sysfile: &Path, model: &str, wiki_dir: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = ["-p", "--output-format", "stream-json", "--verbose", "--system-prompt-snapshot", "on", "--system-prompt-file"].iter().map(|s| s.to_string()).collect();
    a.push(sysfile.display().to_string());
    a.extend(["--model", model, "--allowedTools", "Bash,Read,Grep,Glob,Write", "--dangerously-skip-permissions"].iter().map(|s| s.to_string()));
    if let Some(w) = wiki_dir {
        a.extend(["--add-dir".to_string(), w.to_string()]);
    }
    a
}

/// The wiki pages the session touched, committed: `None` with no wiki configured.
pub fn commit_after(cfg: &Env, sid: &str, before: Option<Result<brain::Snapshot, String>>) -> Option<Result<usize, String>> {
    let dir = Path::new(cfg.wiki.as_deref().filter(|w| !w.is_empty())?);
    let mut attempted: Vec<String> = Vec::new();
    let committed = before?.and_then(|b| {
        let after = brain::snapshot(dir)?;
        attempted = brain::with_announced(dir, brain::touched(&b, &after), &after);
        brain::commit_paths(dir, &attempted, &format!("archivist: {} page(s) from session {sid}\n", attempted.len()))
    });
    let committed = committed.map_err(|e| if attempted.is_empty() { e } else { format!("{e}; paths not landed: {}", attempted.join(", ")) });
    if let Err(e) = &committed {
        log(&format!("archivist: {sid} could not commit the wiki pages it wrote — {e}"));
    }
    Some(committed)
}

/// How a session's run ended, as [`settle`] records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// It ran clean and its pages (if any) are committed.
    Safe,
    /// It ran clean but the wiki checkout holds another writer's changes.
    Retry,
    /// It ran clean but its pages could not be committed.
    CommitFailed,
    /// It ran out of time (`timeout`'s 124, or stopped at the deadline).
    Timeout,
    /// It ended with this rc: a capacity refusal if its log says so, else a failure.
    Ran(i32),
}

impl Outcome {
    pub fn of(rc: i32, committed: &Option<Result<usize, String>>) -> Outcome {
        match (rc, committed) {
            (0, Some(Err(e))) if brain::is_dirty_checkout_refusal(e) => Outcome::Retry,
            (0, Some(Err(_))) => Outcome::CommitFailed,
            (0, _) => Outcome::Safe,
            (124, _) => Outcome::Timeout,
            (rc, _) => Outcome::Ran(rc),
        }
    }
}

/// Everything after the session: the state, cursor, timeout and failure counts, the capacity
/// pause when the account refused it, and (with `digest`) the day's digest. Returns the rc
/// `archive` always returned: 0 safe, 1 retry or commit failure, 124 timeout,
/// `ARC_RC_CAPACITY`, else the session's own.
#[allow(clippy::too_many_arguments)]
pub fn settle(seam: &dyn Seam, cfg: &Env, arc: &Path, sid: &str, at: u64, outcome: Outcome, logf: &Path, digest: bool) -> i32 {
    let tc_file = arc.join(format!("{sid}.timeout_count"));
    let mut tc: u32 = std::fs::read_to_string(&tc_file).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    let effective_timeout = cfg.timeout * (tc as u64 + 1);
    let items: u64 = state::read_state_key(arc, sid, "items_filed").and_then(|s| s.parse().ok()).unwrap_or(0);
    match outcome {
        Outcome::Retry => {
            let retry_at = now_epoch() + candidates::backoff_secs(cfg.fail_backoff, 1);
            let _ = state::write_state_retry(arc, sid, State::Retry, at, items, Some(retry_at));
            log(&format!("archivist: {sid} could not commit — the wiki checkout has another writer's changes; will retry"));
            1
        }
        Outcome::CommitFailed => {
            record_failure(cfg, arc, sid, at, items, "its wiki pages are written but not committed", logf);
            1
        }
        Outcome::Safe => {
            let _ = state::write_state(arc, sid, State::Safe, at, items);
            let _ = set_covered(arc, sid, at);
            let _ = std::fs::remove_file(&tc_file);
            let _ = std::fs::remove_file(arc.join(format!("{sid}.fail_count")));
            log(&format!("archivist: {sid} safe to clear — {items} item(s) filed"));
            if digest {
                let _ = digest_send(seam, arc, &cfg.tz);
            }
            0
        }
        Outcome::Timeout => {
            let budget = cfg.timeout_retries;
            tc += 1;
            if tc >= budget {
                let _ = std::fs::remove_file(&tc_file);
                record_failure(cfg, arc, sid, at, items, &format!("timeout budget {budget} exhausted"), logf);
            } else {
                let _ = std::fs::write(&tc_file, tc.to_string());
                let _ = state::write_state(arc, sid, State::Timeout, at, items);
                log(&format!("archivist: {sid} timed out (attempt {tc}/{budget}, timeout was {effective_timeout}s) — will retry"));
            }
            124
        }
        Outcome::Ran(rc) => {
            if let Some(reset_at) = seam.capacity_reset_at(logf) {
                seam.capacity_pause_set(reset_at, &format!("archivist/{sid}"));
                let _ = state::write_state(arc, sid, State::Capacity, at, items);
                log(&format!("archivist: {sid} deferred — the account refused the session, retrying when the window reopens"));
                ARC_RC_CAPACITY
            } else {
                record_failure(cfg, arc, sid, at, items, &format!("rc={rc} after {items} item(s)"), logf);
                rc
            }
        }
    }
}

/// A failed run is retried after a doubling wait; the `fail_retries`-th consecutive failure
/// is terminal (no `retry_at`) and says which command forces the sweep.
fn record_failure(cfg: &Env, arc: &Path, sid: &str, at: u64, items: u64, what: &str, logf: &Path) {
    let count_file = arc.join(format!("{sid}.fail_count"));
    let n: u32 = std::fs::read_to_string(&count_file).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0) + 1;
    let _ = std::fs::write(&count_file, n.to_string());
    if n >= cfg.fail_retries {
        let _ = state::write_state(arc, sid, State::Failed, at, items);
        log(&format!("archivist: {sid} FAILED for good after {n} consecutive failures ({what}) — see {}; force a sweep with: archivist now {sid}", logf.display()));
    } else {
        let retry_at = now_epoch() + candidates::backoff_secs(cfg.fail_backoff, n);
        let _ = state::write_state_retry(arc, sid, State::Failed, at, items, Some(retry_at));
        log(&format!("archivist: {sid} FAILED ({what}, failure {n}/{}) — will retry; see {}", cfg.fail_retries, logf.display()));
    }
}

pub fn build_candidates(seam: &dyn Seam, cfg: &Env, arc: &Path, now: i64) -> Vec<Candidate> {
    let projects = Path::new(&cfg.token_projects);
    let run_dir = Path::new(&cfg.run);
    let live = transcripts::live_transcripts(projects, run_dir, cfg.idle, now);
    let mut out = Vec::new();
    for (sid, tp) in live {
        let env = seam.ctx_meter_env(&tp);
        let ctx_raw = env.get("SP_CTX_NOW").cloned().unwrap_or_default();
        let turns_raw = env.get("SP_CTX_TURNS").cloned().unwrap_or_default();
        let next = env.get("SP_CTX_NEXT").cloned().unwrap_or_default();
        let band = state::crossed(&next);
        if band < 0 {
            continue; // the meter could not read it
        }
        let cov = numeric_logged(covered_raw(arc, &sid).as_deref(), &format!("session {sid} cursor"));
        let turns_n = numeric_logged(Some(&turns_raw), &format!("session {sid} turns"));
        let drift = turns_n as i64 - cov as i64;
        let prev_state = state::read_state_key(arc, &sid, "state");
        let retry_at = state::read_state_key(arc, &sid, "retry_at").and_then(|t| t.parse().ok());
        let would = candidates::would_archive(drift, cfg.every, prev_state.as_deref(), retry_at, now);
        let ctx_display = if ctx_raw.is_empty() { "-".to_string() } else { ctx_raw.clone() };
        let turns_display = if turns_raw.is_empty() { "-".to_string() } else { turns_raw.clone() };
        let ctx = if ctx_raw.is_empty() { "0".to_string() } else { ctx_raw };
        out.push(Candidate { sid, tp: tp.to_string_lossy().into_owned(), ctx, turns: turns_n, ctx_display, turns_display, next, band, drift, would_archive: would, prev_state });
    }
    out
}

/// `archivist list` — the table the sweep would act on, without acting. Shows a meter
/// that could not be read as `-`, never as `0` — a `0` reads as "measured, and empty".
pub fn list(seam: &dyn Seam, cfg: &Env, arc: &Path) -> String {
    let mut out = format!("{:<40} {:>10} {:>6} {:>8} {:>5} {}\n", "SESSION", "CONTEXT", "TURNS", "BAND", "DRIFT", "WOULD");
    for c in build_candidates(seam, cfg, arc, now_epoch()) {
        out.push_str(&format!("{:<40} {:>10} {:>6} {:>8} {:>5} {}\n", c.sid, c.ctx_display, c.turns_display, c.band, c.drift, if c.would_archive { "archive" } else { "hold" }));
    }
    out
}

/// `archivist sweep` — honours the capacity pause, archives the most-drifted candidates
/// up to the per-pass budget, and forgets bookkeeping for sessions whose transcript is
/// gone. Returns the log lines it printed, for a caller that wants them (e.g. a test).
pub fn sweep(seam: &dyn Seam, cfg: &Env, arc: &Path) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(left) = seam.capacity_paused() {
        lines.push(log(&format!("archivist: skipped — account capacity paused for another {left}s")));
        mark_skipped(arc);
        return lines;
    }

    let mut cands = build_candidates(seam, cfg, arc, now_epoch());
    candidates::sort_by_drift_desc(&mut cands);

    let mut archived = 0u32;
    for c in &cands {
        if !c.would_archive {
            continue;
        }
        if archived >= cfg.per_pass {
            lines.push(log(&format!("archivist: {} deferred — budget of {} reached (drift {})", c.sid, cfg.per_pass, c.drift)));
            continue;
        }
        let why = format!("turns since last sweep ({}) >= {}", c.drift, cfg.every);
        let rc = archive(seam, cfg, arc, &c.sid, Path::new(&c.tp), c.turns, &c.ctx, &why, false);
        if rc == ARC_RC_CAPACITY {
            lines.push(log("archivist: sweep stopped — the account's window is shut; the rest of this pass is deferred"));
            break;
        }
        if rc == 0 {
            archived += 1;
        }
    }

    mark_ran(arc);
    forget_stale_sessions(cfg, arc, &mut lines);
    lines
}

/// `sweep.state` says this pass ran. A removal raises no event the status line's writer can
/// see, a write does.
pub fn mark_ran(arc: &Path) {
    let _ = std::fs::create_dir_all(arc);
    let _ = std::fs::write(arc.join("sweep.state"), "sweep_state=ran\n");
}

/// `sweep.state`: this pass was skipped for the account's capacity.
pub fn mark_skipped(arc: &Path) {
    let _ = std::fs::create_dir_all(arc);
    let _ = std::fs::write(arc.join("sweep.state"), format!("sweep_state=skipped\nreason=capacity\nat={}\n", now_epoch()));
}

/// Every session with bookkeeping under `arc` whose transcript is gone.
pub fn stale_sessions(cfg: &Env, arc: &Path) -> Vec<String> {
    let projects = Path::new(&cfg.token_projects);
    let Ok(rd) = std::fs::read_dir(arc) else { return vec![] };
    let mut sessions: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().map(|x| x == "state").unwrap_or(false)).then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))?
        })
        .filter(|s| s != "sweep")
        .collect();
    sessions.sort();
    sessions.dedup();
    sessions.retain(|sid| !transcript_exists(projects, sid));
    sessions
}

/// Forgets every stale session: its nine bookkeeping files and its log.
pub fn forget_stale_sessions(cfg: &Env, arc: &Path, lines: &mut Vec<String>) {
    let projects = Path::new(&cfg.token_projects);
    let Ok(rd) = std::fs::read_dir(arc) else { return };
    let mut sessions: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().map(|x| x == "state").unwrap_or(false)).then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))?
        })
        .filter(|s| s != "sweep")
        .collect();
    sessions.sort();
    sessions.dedup();
    for sid in sessions {
        if transcript_exists(projects, &sid) {
            continue;
        }
        for suffix in [".state", ".hwm", ".covered", ".filed", ".filed.lock", ".notified", ".lock", ".timeout_count", ".fail_count"] {
            let _ = std::fs::remove_file(arc.join(format!("{sid}{suffix}")));
        }
        let _ = std::fs::remove_file(Path::new(&cfg.run).join(format!("archivist-{sid}.log")));
        lines.push(log(&format!("archivist: forgot {sid} — its transcript is gone")));
    }
}

fn transcript_exists(projects: &Path, sid: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(projects) else { return false };
    for dir in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        if dir.join(format!("{sid}.jsonl")).is_file() {
            return true;
        }
    }
    false
}

/// `archivist now [<session-or-path>]` — the manual "hibernate" path.
pub fn now_cmd(seam: &dyn Seam, cfg: &Env, arc: &Path, arg: Option<&str>) -> i32 {
    let projects = Path::new(&cfg.token_projects);
    let (sid, tp): (String, PathBuf) = match arg {
        Some(a) if a.contains('/') => {
            let tp = PathBuf::from(a);
            let sid = tp.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            (sid, tp)
        }
        Some(a) => match transcripts::find_transcript(projects, a) {
            Some(p) => (a.to_string(), p),
            None => {
                eprintln!("archivist: no transcript for '{a}'");
                return 1;
            }
        },
        None => match transcripts::newest_transcript(projects) {
            Some(x) => x,
            None => {
                eprintln!("archivist: no transcript for 'the newest session'");
                return 1;
            }
        },
    };
    if !tp.is_file() {
        eprintln!("archivist: no transcript for '{}'", arg.unwrap_or("the newest session"));
        return 1;
    }
    let env = seam.ctx_meter_env(&tp);
    let ctx = numeric_logged(env.get("SP_CTX_NOW").map(String::as_str), &format!("session {sid} ctx")).to_string();
    let turns = numeric_logged(env.get("SP_CTX_TURNS").map(String::as_str), &format!("session {sid} turns"));
    archive(seam, cfg, arc, &sid, &tp, turns, &ctx, "asked for by hand", true)
}

/// `archivist mark <session> <state> [<items>]`.
pub fn mark(arc: &Path, sid: &str, st: &str, items_arg: Option<&str>) -> Result<(), String> {
    let state = State::parse(st).ok_or_else(|| format!("unknown archivist state '{st}'"))?;
    let at: u64 = state::read_state_key(arc, sid, "at_turn")
        .ok_or_else(|| format!("no archivist run in progress for {sid} — nothing to mark"))?
        .parse()
        .unwrap_or(0);
    let items: u64 = items_arg
        .map(str::to_string)
        .or_else(|| state::read_state_key(arc, sid, "items_filed"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    state::write_state(arc, sid, state, at, items).map_err(|e| e.to_string())
}

/// `archivist state [<session>]`.
pub fn state_cmd(arc: &Path, sid: Option<&str>) -> String {
    if let Some(s) = sid {
        return std::fs::read_to_string(arc.join(format!("{s}.state"))).unwrap_or_else(|_| "state=none\n".to_string());
    }
    let Ok(rd) = std::fs::read_dir(arc) else {
        return "no session has been archived\n".to_string();
    };
    let mut sessions: Vec<String> = rd
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            (p.extension().map(|x| x == "state").unwrap_or(false)).then(|| p.file_stem().map(|s| s.to_string_lossy().into_owned()))?
        })
        .collect();
    if sessions.is_empty() {
        return "no session has been archived\n".to_string();
    }
    sessions.sort();
    let mut out = String::new();
    for s in sessions {
        if s == "sweep" {
            continue;
        }
        let state = state::read_state_key(arc, &s, "state").unwrap_or_default();
        let at = state::read_state_key(arc, &s, "at_turn").unwrap_or_default();
        let items = state::read_state_key(arc, &s, "items_filed").unwrap_or_default();
        out.push_str(&format!("{s}\t{state}\t{at} turn\t{items} filed\n"));
    }
    out
}

/// The next local midnight in `tz` (the host's own when empty), epoch seconds.
pub fn next_midnight(tz: &str) -> Option<i64> {
    let mut c = spira_config::bounded::bounded("date");
    c.args(["-d", "tomorrow 00:00", "+%s"]);
    if tz.is_empty() {
        c.env_remove("TZ");
    } else {
        c.env("TZ", tz);
    }
    let out = c.stdin(std::process::Stdio::null()).output().ok().filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// When a digest held for today may go: the next local midnight, `None` when none is held or the one held is not for today's sending.
pub fn digest_held_until(seam: &dyn Seam, arc: &Path, tz: &str) -> Option<i64> {
    let pending = std::fs::read_to_string(arc.join("digest.pending")).unwrap_or_default();
    let sent_on = std::fs::read_to_string(arc.join("digest.sent")).unwrap_or_default();
    (!pending.trim().is_empty() && sent_on.trim() == seam.today(tz)).then(|| next_midnight(tz)).flatten()
}

/// `archivist record <line>` — queue one finding's location for the next digest.
pub fn digest_record(arc: &Path, line: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(arc)?;
    let _g = lock::wait_lock(&arc.join("digest.lock"));
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(arc.join("digest.pending"))?;
    use std::io::Write;
    writeln!(f, "{line}")
}

/// `archivist digest-send` — mail today's digest at most once a day, then empty the
/// queue. Every finding's durable home is a bead, a note or a wiki page; this index is
/// disposable — deleting it loses nothing.
pub fn digest_send(seam: &dyn Seam, arc: &Path, tz: &str) -> Result<(), String> {
    std::fs::create_dir_all(arc).map_err(|e| e.to_string())?;
    let _g = lock::wait_lock(&arc.join("digest.lock"));
    let pending_path = arc.join("digest.pending");
    let pending = std::fs::read_to_string(&pending_path).unwrap_or_default();
    if pending.trim().is_empty() {
        log("archivist: digest — nothing pending");
        return Ok(());
    }
    let today = seam.today(tz);
    let sent_path = arc.join("digest.sent");
    let sent_on = std::fs::read_to_string(&sent_path).unwrap_or_default().trim().to_string();
    let n = pending.lines().filter(|l| !l.is_empty()).count();
    if sent_on == today {
        log(&format!("archivist: digest — already sent today ({today}); {n} item(s) held for the next one"));
        return Ok(());
    }
    let body = format!("## Note\nRecorded today, and where:\n\n{pending}");
    match seam.mail_send_digest(&format!("Archivist digest: {n} item(s) recorded today"), &body) {
        Ok(true) => {
            let _ = std::fs::write(&sent_path, format!("{today}\n"));
            let _ = std::fs::write(&pending_path, "");
            log(&format!("archivist: digest sent — {n} item(s)"));
            Ok(())
        }
        Ok(false) | Err(_) => {
            log(&format!("archivist: digest send failed — {n} item(s) left pending"));
            Err("digest send failed".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::seam::fake::FakeSeam;

    /// A plain `Env` literal — these tests exercise `sweep`/`mark`/etc, which take config as
    /// an argument, so they must not go through `config::resolve`'s real
    /// `spira_config::process::cfg` door (a process-global `OnceLock`; `config.rs`'s own test
    /// is the only one in this crate allowed to touch it). Values mirror what `spira/conf.sh`
    /// used to default these keys to, for continuity with this test suite's existing fixtures.
    fn cfg() -> Env {
        Env {
            db: ".".to_string(),
            run: "tmp".to_string(),
            runes: String::new(),
            token_projects: String::new(),
            wiki: None,
            agent: "claude".to_string(),
            tz: "UTC".to_string(),
            every: 40,
            idle: 1800,
            ctx_warn: 200_000,
            ctx_high: 400_000,
            ctx_limit: 1_000_000,
            model: "claude-opus-5".to_string(),
            timeout: 900,
            per_pass: 1,
            timeout_retries: 3,
            fail_retries: 3,
            fail_backoff: 600,
            claude_config_dir: None,
        }
    }

    #[test_id(twcpwpk)]
    #[test]
    fn archive_hands_the_session_the_configured_sign_in_directory() {
        for dir in [Some(PathBuf::from("acct/archivist")), None] {
            let tmp = testkit::TempDir::new("archivist-signin");
            let arc = tmp.join("archivist");
            std::fs::create_dir_all(arc.join("cwd")).unwrap();
            let tp = tmp.join("t.jsonl");
            std::fs::write(&tp, "").unwrap();
            std::fs::write(tmp.join("archivist.md"), "prompt").unwrap();
            let seam = FakeSeam::new();
            let cfg = Env { claude_config_dir: dir.clone(), runes: tmp.display().to_string(), ..cfg() };
            archive(&seam, &cfg, &arc, "s1", &tp, 1, "0", "why", false);
            assert_eq!(*seam.agent_dirs.borrow(), vec![dir]);
        }
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tmg5hsw)]
    #[test]
    fn sweep_skips_entirely_while_capacity_is_paused() {
        let dir = testkit::TempDir::new("archivist-run");
        let seam = FakeSeam::new();
        *seam.paused.borrow_mut() = Some(120);
        let lines = sweep(&seam, &cfg(), &dir);
        assert!(lines.iter().any(|l| l.contains("capacity paused for another 120s")));
        assert!(dir.join("sweep.state").is_file());
        let text = std::fs::read_to_string(dir.join("sweep.state")).unwrap();
        assert!(text.contains("reason=capacity"));
        assert!(text.contains("sweep_state=skipped"), "a paused sweep reports skipped, not idle: {text}");

        *seam.paused.borrow_mut() = None;
        sweep(&seam, &cfg(), &dir);
        let text = std::fs::read_to_string(dir.join("sweep.state")).unwrap();
        assert!(text.contains("sweep_state=ran") && !text.contains("skipped"), "the next normal pass replaces the skipped state: {text}");
    }

    fn claim_ask_for(dir: &Path, sid: &str, key: &str, question: &str, open: &str, transcript: Option<&Path>) -> AskClaim {
        claim_ask(dir, sid, key, &AskQuery { question, beads: &[] }, open, transcript, 1_793_356_200).unwrap()
    }

    const FILED_TRANSCRIPT: &str = concat!(
        r#"{"type":"assistant","timestamp":"2026-10-30T10:00:00Z","message":{"id":"m1","content":[{"type":"tool_use","id":"tu1","name":"Bash","input":{"command":"mail send operator --subject \"approve kit-catalog v2 rollout\" --kind question"}}]}}"#,
        "\n",
        r#"{"type":"user","timestamp":"2026-10-30T10:00:01Z","message":{"content":[{"type":"tool_result","tool_use_id":"tu1","content":"filed sp-e1k1gt"}]}}"#,
    );
    const OPEN_KIT: &str = r#"[{"id":"sp-e1k1gt","title":"Approve kit-catalog v2 rollout","description":"the v2 catalog"}]"#;

    #[test_id(thm3r53)]
    #[test]
    fn claim_ask_leaves_an_unrelated_open_ask_from_blocking_a_new_question() {
        let dir = testkit::TempDir::new("archivist-run");
        let got = claim_ask_for(&dir, "s", "t0", "How many days should closed-ask mail be retained?", OPEN_KIT, None);
        assert_eq!(got.exit_code(), 0);
    }

    #[test_id(tex7bpg)]
    #[test]
    fn claim_ask_holds_a_question_already_open_in_the_store_exit_4() {
        let dir = testkit::TempDir::new("archivist-run");
        let got = claim_ask_for(&dir, "s", "t1", "Approve the kit-catalog v2 rollout?", OPEN_KIT, None);
        assert!(matches!(&got, AskClaim::Held(w) if w.contains("sp-e1k1gt")), "held by the store, naming the ask");
        assert_eq!(got.exit_code(), 4);
    }

    #[test_id(tei2c4f)]
    #[test]
    fn claim_ask_holds_a_question_the_transcript_shows_filed_with_an_id_exit_4() {
        let dir = testkit::TempDir::new("archivist-run");
        let tp = dir.join("conc-1.jsonl");
        std::fs::write(&tp, FILED_TRANSCRIPT).unwrap();
        let got = claim_ask_for(&dir, "s", "t2", "Approve the kit-catalog v2 rollout?", "[]", Some(&tp));
        assert_eq!(got.exit_code(), 4);
    }

    #[test_id(ttube46)]
    #[test]
    fn claim_ask_files_an_unrecorded_question_then_refuses_the_same_key_exit_3() {
        let dir = testkit::TempDir::new("archivist-run");
        let tp = dir.join("conc-1.jsonl");
        std::fs::write(&tp, FILED_TRANSCRIPT).unwrap();
        let q = "How many days should closed-ask mail be retained?";
        assert_eq!(claim_ask_for(&dir, "s", "t3", q, "[]", Some(&tp)).exit_code(), 0);
        assert_eq!(claim_ask_for(&dir, "s", "t3", q, "[]", Some(&tp)).exit_code(), 3);
    }

    #[test_id(tvmknqp)]
    #[test]
    fn claim_ask_records_the_key_even_when_the_question_is_held() {
        let dir = testkit::TempDir::new("archivist-run");
        let q = "Approve the kit-catalog v2 rollout?";
        assert_eq!(claim_ask_for(&dir, "s", "t4", q, OPEN_KIT, None).exit_code(), 4);
        assert_eq!(claim_ask_for(&dir, "s", "t4", q, OPEN_KIT, None).exit_code(), 3, "a rerun does not ask again");
    }

    #[test_id(t4u8new)]
    #[test]
    fn mark_requires_a_run_in_progress() {
        let dir = testkit::TempDir::new("archivist-run");
        let err = mark(&dir, "sess-1", "archiving", None).unwrap_err();
        assert!(err.contains("nothing to mark"));
    }

    #[test_id(t8z5wnb)]
    #[test]
    fn mark_rejects_an_unknown_state() {
        let dir = testkit::TempDir::new("archivist-run");
        state::write_state(&dir, "sess-1", State::Sweeping, 5, 0).unwrap();
        let err = mark(&dir, "sess-1", "bogus", None).unwrap_err();
        assert!(err.contains("unknown archivist state"));
    }

    #[test_id(t004tag)]
    #[test]
    fn mark_updates_state_and_items_keeping_at_turn() {
        let dir = testkit::TempDir::new("archivist-run");
        state::write_state(&dir, "sess-1", State::Sweeping, 5, 0).unwrap();
        mark(&dir, "sess-1", "archiving", Some("3")).unwrap();
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("archiving".into()));
        assert_eq!(state::read_state_key(&dir, "sess-1", "at_turn"), Some("5".into()));
        assert_eq!(state::read_state_key(&dir, "sess-1", "items_filed"), Some("3".into()));
    }

    #[test_id(toovc92)]
    #[test]
    fn state_cmd_with_no_sessions_says_so() {
        let dir = testkit::TempDir::new("archivist-run");
        assert_eq!(state_cmd(&dir, None), "no session has been archived\n");
    }

    #[test_id(tnjqp4m)]
    #[test]
    fn state_cmd_lists_every_session_but_the_sweep_pseudo_session() {
        let dir = testkit::TempDir::new("archivist-run");
        state::write_state(&dir, "sess-1", State::Safe, 10, 2).unwrap();
        std::fs::write(dir.join("sweep.state"), "sweep_state=skipped\n").unwrap();
        let out = state_cmd(&dir, None);
        assert!(out.contains("sess-1\tsafe\t10 turn\t2 filed\n"));
        assert!(!out.contains("sweep\t"));
    }

    #[test_id(tgxdqcg)]
    #[test]
    fn a_run_killed_after_two_of_five_items_refiles_only_the_other_three() {
        let dir = testkit::TempDir::new("archivist-run");
        let items = ["t3-5:a", "t6-8:b", "t9-9:c", "t10-12:d", "t13-14:e"];
        let mut filed = Vec::new();
        for k in &items[..2] {
            assert!(claim(&dir, "sess-1", k).unwrap());
            filed.push(*k);
        }
        for k in items {
            if claim(&dir, "sess-1", k).unwrap() {
                filed.push(k);
            }
        }
        assert_eq!(filed, ["t3-5:a", "t6-8:b", "t9-9:c", "t10-12:d", "t13-14:e"]);
        assert!(!claim(&dir, "sess-1", "t3-5:a").unwrap());
        assert!(claim(&dir, "sess-2", "t3-5:a").unwrap(), "keys are per session");
    }

    #[test_id(t2snig8)]
    #[test]
    fn claim_refuses_an_empty_or_multiline_key() {
        let dir = testkit::TempDir::new("archivist-run");
        assert!(claim(&dir, "s", "  ").is_err());
        assert!(claim(&dir, "s", "a\nb").is_err());
    }

    #[test_id(tiwvzzr)]
    #[test]
    fn progress_only_moves_the_covered_mark_forward_and_not_past_the_turn_read() {
        let dir = testkit::TempDir::new("archivist-run");
        assert!(progress(&dir, "s", 5).is_err());
        state::write_state(&dir, "s", State::Archiving, 20, 0).unwrap();
        progress(&dir, "s", 8).unwrap();
        assert_eq!(covered_raw(&dir, "s"), Some("8".into()));
        progress(&dir, "s", 3).unwrap();
        assert_eq!(covered_raw(&dir, "s"), Some("8".into()));
        progress(&dir, "s", 99).unwrap();
        assert_eq!(covered_raw(&dir, "s"), Some("20".into()));
    }

    #[test_id(tv2au10)]
    #[test]
    fn a_failed_run_keeps_its_ledger_and_the_next_prompt_lists_it() {
        let dir = testkit::TempDir::new("archivist-run");
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "task {{FILED}}").unwrap();
        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        claim(&dir, "sess-1", "t3-5:a").unwrap();
        let seam = FakeSeam::new();
        *seam.agent_rc.borrow_mut() = 1;
        archive(&seam, &c, &dir, "sess-1", Path::new("tmp/sess-1.jsonl"), 10, "5", "t", false);
        assert!(seam.agent_calls.borrow()[0].contains("    t3-5:a"));
        assert_eq!(covered_raw(&dir, "sess-1"), None);
        assert!(!claim(&dir, "sess-1", "t3-5:a").unwrap());
    }

    #[test_id(tnpwm0f)]
    #[test]
    fn digest_record_appends_a_line() {
        let dir = testkit::TempDir::new("archivist-run");
        digest_record(&dir, "sp-1: a finding").unwrap();
        digest_record(&dir, "sp-2: another").unwrap();
        let text = std::fs::read_to_string(dir.join("digest.pending")).unwrap();
        assert_eq!(text, "sp-1: a finding\nsp-2: another\n");
    }

    #[test_id(tpxafy5)]
    #[test]
    fn digest_send_with_nothing_pending_does_not_mail() {
        let dir = testkit::TempDir::new("archivist-run");
        let seam = FakeSeam::new();
        digest_send(&seam, &dir, "UTC").unwrap();
        assert!(seam.digests_sent.borrow().is_empty());
    }

    // covers: UC-operator-channel-05
    #[test_id(tr8mxwv)]
    #[test]
    fn the_digest_clears_the_mail_lint_and_the_same_note_without_digest_is_refused() {
        let dir = testkit::TempDir::new("archivist-run");
        digest_record(&dir, "sp-1: filed a bead for the stuck gate").unwrap();
        let seam = FakeSeam::new();
        *seam.today_value.borrow_mut() = "2026-09-30".to_string();
        digest_send(&seam, &dir, "UTC").unwrap();
        let (subject, body) = seam.digests_sent.borrow()[0].clone();
        let kinds = testkit::manifest_dir().join("../spira/mail/kinds");
        let note = |digest| mail::lint::LintInput { from: crate::seam::DIGEST_FROM, subject: &subject, kind: "note", default: "", urgent: false, body: &body, digest };
        mail::lint::lint_check(&note(true), &kinds, "sp").unwrap();
        let refused = mail::lint::lint_check(&note(false), &kinds, "sp").unwrap_err();
        assert!(refused.contains("archivist note refused"), "{refused}");
    }

    #[test_id(t41fpb8)]
    #[test]
    fn digest_send_mails_once_and_then_holds_for_the_same_day() {
        let dir = testkit::TempDir::new("archivist-run");
        digest_record(&dir, "sp-1: found something").unwrap();
        let seam = FakeSeam::new();
        *seam.today_value.borrow_mut() = "2026-09-30".to_string();
        digest_send(&seam, &dir, "UTC").unwrap();
        assert_eq!(seam.digests_sent.borrow().len(), 1);
        assert!(std::fs::read_to_string(dir.join("digest.pending")).unwrap().is_empty());

        // a second finding arrives the same day: not sent again, held instead.
        digest_record(&dir, "sp-2: found another thing").unwrap();
        digest_send(&seam, &dir, "UTC").unwrap();
        assert_eq!(seam.digests_sent.borrow().len(), 1, "same-day digest must not be sent twice");
    }

    #[test_id(tgf7bcf)]
    #[test]
    fn a_digest_held_for_today_waits_for_the_next_midnight_and_nothing_else_waits() {
        let dir = testkit::TempDir::new("archivist-run");
        let seam = FakeSeam::new();
        *seam.today_value.borrow_mut() = "2026-09-30".to_string();
        assert_eq!(digest_held_until(&seam, &dir, "UTC"), None, "nothing is pending");
        digest_record(&dir, "sp-1: found something").unwrap();
        assert_eq!(digest_held_until(&seam, &dir, "UTC"), None, "nothing was sent today, so it goes at once");
        digest_send(&seam, &dir, "UTC").unwrap();
        digest_record(&dir, "sp-2: found another thing").unwrap();
        let now = now_epoch();
        let midnight = digest_held_until(&seam, &dir, "UTC").expect("held for today");
        assert!(midnight > now && midnight <= now + 86_400 && midnight % 86_400 == 0, "{midnight} is not the next UTC midnight after {now}");
    }

    #[test_id(teo4gye)]
    #[test]
    fn digest_send_on_a_new_day_sends_again() {
        let dir = testkit::TempDir::new("archivist-run");
        digest_record(&dir, "sp-1: day one").unwrap();
        let seam = FakeSeam::new();
        *seam.today_value.borrow_mut() = "2026-09-30".to_string();
        digest_send(&seam, &dir, "UTC").unwrap();

        digest_record(&dir, "sp-2: day two").unwrap();
        *seam.today_value.borrow_mut() = "2026-10-01".to_string();
        digest_send(&seam, &dir, "UTC").unwrap();
        assert_eq!(seam.digests_sent.borrow().len(), 2);
    }

    #[test_id(t75jjlc)]
    #[test]
    fn archive_refuses_a_second_concurrent_run_of_the_same_session() {
        let dir = testkit::TempDir::new("archivist-run");
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "prompt {{SESSION}}").unwrap();
        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        let seam = FakeSeam::new();

        // Hold the per-session lock ourselves, simulating another archive in flight.
        let held = lock::try_lock(&dir.join("sess-1.lock"));
        assert!(matches!(held, Acquire::Held(_)));
        let rc = archive(&seam, &c, &dir, "sess-1", Path::new("tmp/sess-1.jsonl"), 10, "5", "test", false);
        assert_eq!(rc, 75);
        assert!(seam.agent_calls.borrow().is_empty(), "the agent must never run while the session lock is held elsewhere");
    }

    #[test_id(tprs9i5)]
    #[test]
    fn archive_writes_safe_state_and_advances_the_cursor_on_success() {
        let dir = testkit::TempDir::new("archivist-run");
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "system\n<!-- task -->\ntask for {{SESSION}}").unwrap();
        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        let seam = FakeSeam::new();
        *seam.agent_rc.borrow_mut() = 0;

        let rc = archive(&seam, &c, &dir, "sess-1", Path::new("tmp/sess-1.jsonl"), 10, "5", "test run", false);
        assert_eq!(rc, 0);
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("safe".into()));
        assert_eq!(covered_raw(&dir, "sess-1"), Some("10".to_string()));
        assert_eq!(seam.agent_calls.borrow().len(), 1);
        assert!(seam.agent_calls.borrow()[0].contains("task for sess-1"));
    }

    // A fork elsewhere in the test binary can briefly hold a copy of a just-dropped flock fd,
    // so a lock refusal (75) is retried; the timeout accounting under test is unaffected.
    fn archive_past_lock_contention(seam: &FakeSeam, c: &Env, dir: &Path) -> i32 {
        for _ in 0..200 {
            let rc = archive(seam, c, dir, "sess-1", Path::new("tmp/s.jsonl"), 10, "5", "t", false);
            if rc != 75 {
                return rc;
            }
            // clock-safe: paces a retry; the exit code 75 it polls is the signal
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        75
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tsacyiv)]
    #[test]
    fn archive_on_timeout_retries_until_the_budget_then_fails() {
        let dir = testkit::TempDir::new("archivist-run");
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "task").unwrap();
        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        c.timeout_retries = 2;
        let seam = FakeSeam::new();
        *seam.agent_rc.borrow_mut() = 124;

        let rc1 = archive_past_lock_contention(&seam, &c, &dir);
        assert_eq!(rc1, 124);
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("timeout".into()));

        let rc2 = archive_past_lock_contention(&seam, &c, &dir);
        assert_eq!(rc2, 124);
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("failed".into()), "budget of 2 exhausted on the second timeout");
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tgk59u6)]
    #[test]
    fn archive_on_capacity_refusal_pauses_and_returns_the_capacity_code() {
        let dir = testkit::TempDir::new("archivist-run");
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "task").unwrap();
        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        let seam = FakeSeam::new();
        *seam.agent_rc.borrow_mut() = 1;
        *seam.reset_at.borrow_mut() = Some(999_999);

        let rc = archive(&seam, &c, &dir, "sess-1", Path::new("tmp/s.jsonl"), 10, "5", "t", false);
        assert_eq!(rc, ARC_RC_CAPACITY);
        assert_eq!(seam.pause_calls.borrow()[0], (999_999, "archivist/sess-1".to_string()));
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("capacity".into()));
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tk87qbf)]
    #[test]
    fn sweep_defers_past_the_per_pass_budget() {
        let dir = testkit::TempDir::new("archivist-run");
        let projects = testkit::TempDir::new("archivist-projects");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(projects.join("p").join("sess-a.jsonl"), "x").unwrap();
        std::fs::write(projects.join("p").join("sess-b.jsonl"), "x").unwrap();
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "task").unwrap();

        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        c.token_projects = projects.path().to_string_lossy().into_owned();
        c.per_pass = 1;
        c.every = 1;

        let seam = FakeSeam::new();
        *seam.agent_rc.borrow_mut() = 0;
        let a_path = projects.join("p").join("sess-a.jsonl").to_string_lossy().into_owned();
        let b_path = projects.join("p").join("sess-b.jsonl").to_string_lossy().into_owned();
        let mut env_a = std::collections::HashMap::new();
        env_a.insert("SP_CTX_NOW".into(), "10".into());
        env_a.insert("SP_CTX_TURNS".into(), "50".into());
        env_a.insert("SP_CTX_NEXT".into(), "warn".into());
        seam.ctx_env.borrow_mut().insert(a_path, env_a.clone());
        let mut env_b = env_a.clone();
        env_b.insert("SP_CTX_TURNS".into(), "5".into());
        seam.ctx_env.borrow_mut().insert(b_path, env_b);

        let lines = sweep(&seam, &c, &dir);
        // a has more drift (50) than b (5), so a is archived and b is deferred.
        assert_eq!(seam.agent_calls.borrow().len(), 1);
        assert!(lines.iter().any(|l| l.contains("sess-b deferred")));
    }

    fn one_session_fixture(turns: &str) -> (testkit::TempDir, testkit::TempDir, testkit::TempDir, Env, FakeSeam) {
        let dir = testkit::TempDir::new("archivist-run");
        let projects = testkit::TempDir::new("archivist-projects");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(projects.join("p").join("sess-a.jsonl"), "x").unwrap();
        let runes = testkit::TempDir::new("archivist-runes");
        std::fs::write(runes.join("archivist.md"), "task").unwrap();
        let mut c = cfg();
        c.runes = runes.path().to_string_lossy().into_owned();
        c.run = dir.path().to_string_lossy().into_owned();
        c.token_projects = projects.path().to_string_lossy().into_owned();
        c.every = 1;
        let seam = FakeSeam::new();
        let mut env = std::collections::HashMap::new();
        env.insert("SP_CTX_NOW".into(), "10".into());
        env.insert("SP_CTX_TURNS".into(), turns.into());
        env.insert("SP_CTX_NEXT".into(), "warn".into());
        seam.ctx_env.borrow_mut().insert(projects.join("p").join("sess-a.jsonl").to_string_lossy().into_owned(), env);
        (dir, projects, runes, c, seam)
    }

    #[test_id(tu1wjpa)]
    #[test]
    fn a_failed_session_is_swept_again_once_its_backoff_has_elapsed() {
        let (dir, _p, _r, c, seam) = one_session_fixture("50");
        state::write_state_retry(&dir, "sess-a", State::Failed, 50, 0, Some(now_epoch() + 3600)).unwrap();
        sweep(&seam, &c, &dir);
        assert_eq!(seam.agent_calls.borrow().len(), 0, "still inside the backoff");

        state::write_state_retry(&dir, "sess-a", State::Failed, 50, 0, Some(now_epoch() - 1)).unwrap();
        sweep(&seam, &c, &dir);
        assert_eq!(seam.agent_calls.borrow().len(), 1);
        assert_eq!(state::read_state_key(&dir, "sess-a", "state"), Some("safe".into()));
    }

    #[test_id(tr1p55c)]
    #[test]
    fn a_terminal_failure_is_not_swept_but_now_forces_it() {
        let (dir, _p, _r, c, seam) = one_session_fixture("50");
        state::write_state(&dir, "sess-a", State::Failed, 50, 0).unwrap();
        sweep(&seam, &c, &dir);
        assert_eq!(seam.agent_calls.borrow().len(), 0);
        assert_eq!(now_cmd(&seam, &c, &dir, Some("sess-a")), 0);
        assert_eq!(seam.agent_calls.borrow().len(), 1);
        assert_eq!(state::read_state_key(&dir, "sess-a", "state"), Some("safe".into()));
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tm3jqua)]
    #[test]
    fn consecutive_failures_back_off_and_the_last_is_terminal() {
        let (dir, _p, _r, mut c, seam) = one_session_fixture("50");
        c.fail_retries = 2;
        *seam.agent_rc.borrow_mut() = 3;
        archive_past_lock_contention(&seam, &c, &dir);
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("failed".into()));
        let first: i64 = state::read_state_key(&dir, "sess-1", "retry_at").expect("retrying").parse().unwrap();
        assert!(first > now_epoch() + 500, "first wait is the configured base");
        archive_past_lock_contention(&seam, &c, &dir);
        assert_eq!(state::read_state_key(&dir, "sess-1", "state"), Some("failed".into()));
        assert_eq!(state::read_state_key(&dir, "sess-1", "retry_at"), None, "the second consecutive failure is terminal");
    }

    fn sessions_fixture(turns: &[(&str, &str)]) -> (testkit::TempDir, testkit::TempDir, testkit::TempDir, Env, FakeSeam) {
        let (dir, projects, runes, mut c, seam) = one_session_fixture("0");
        seam.ctx_env.borrow_mut().clear();
        std::fs::remove_file(projects.join("p").join("sess-a.jsonl")).unwrap();
        c.every = 40;
        for (sid, n) in turns {
            let tp = projects.join("p").join(format!("{sid}.jsonl"));
            std::fs::write(&tp, "x").unwrap();
            let env: std::collections::HashMap<String, String> = [("SP_CTX_NOW", "10"), ("SP_CTX_TURNS", *n), ("SP_CTX_NEXT", "warn")]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            seam.ctx_env.borrow_mut().insert(tp.to_string_lossy().into_owned(), env);
        }
        std::fs::write(runes.join("archivist.md"), "task for {{SESSION}}").unwrap();
        (dir, projects, runes, c, seam)
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(t4u7txk)]
    #[test]
    fn a_sweep_archives_sessions_drifted_to_every_most_drifted_first_and_defers_the_rest() {
        let (dir, _p, _r, mut c, seam) = sessions_fixture(&[("s-low", "39"), ("s-edge", "40"), ("s-mid", "45"), ("s-top", "50")]);
        c.per_pass = 2;
        let lines = sweep(&seam, &c, &dir);
        let calls = seam.agent_calls.borrow();
        assert_eq!(calls.len(), 2, "the per-pass budget bounds the archives");
        assert!(calls[0].contains("s-top") && calls[1].contains("s-mid"), "most drifted first: {calls:?}");
        assert!(lines.iter().any(|l| l.contains("s-edge deferred")), "drift exactly EVERY qualifies, and is deferred for budget");
        assert!(!lines.iter().any(|l| l.contains("s-low")), "drift below EVERY is not a candidate");
        assert_eq!(state::read_state_key(&dir, "s-low", "state"), None);
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tfox3w8)]
    #[test]
    fn an_account_refusal_mid_sweep_records_capacity_raises_a_pause_and_stops_the_pass() {
        let (dir, _p, _r, mut c, seam) = sessions_fixture(&[("s-one", "50"), ("s-two", "45")]);
        c.per_pass = 5;
        *seam.agent_rc.borrow_mut() = 1;
        *seam.reset_at.borrow_mut() = Some(999_999);
        let lines = sweep(&seam, &c, &dir);
        assert_eq!(seam.agent_calls.borrow().len(), 1, "the second session is never attempted");
        assert_eq!(seam.pause_calls.borrow().len(), 1);
        assert_eq!(state::read_state_key(&dir, "s-one", "state"), Some("capacity".into()));
        assert!(lines.iter().any(|l| l.contains("sweep stopped")));
        assert_eq!(state::read_state_key(&dir, "s-two", "state"), None);
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tc7d38s)]
    #[test]
    fn a_bad_cursor_is_coerced_to_zero_and_logged_and_the_session_is_still_swept() {
        let (_n, note) = numeric_noted(Some("-"), "session s-bad cursor");
        assert!(note.expect("a coercion is reported").contains("session s-bad cursor is '-' — treating as 0"));
        assert!(numeric_noted(Some("7"), "x").1.is_none(), "a good value is not reported");

        let (dir, _p, _r, mut c, seam) = sessions_fixture(&[("s-bad", "50"), ("s-ok", "45")]);
        c.per_pass = 5;
        std::fs::write(dir.join("s-bad.covered"), "turn=-\n").unwrap();
        sweep(&seam, &c, &dir);
        let calls = seam.agent_calls.borrow();
        assert_eq!(calls.len(), 2, "the bad cursor neither aborts the sweep nor hides the session");
        assert_eq!(covered_raw(&dir, "s-bad").as_deref(), Some("50"), "the cursor is rewritten as a number, never left as '-'");
    }

    // covers: UC-ops-detection-remediation-35
    #[test_id(tq4flup)]
    #[test]
    fn a_crashed_session_is_failed_and_excluded_from_the_next_sweep() {
        let (dir, _p, _r, mut c, seam) = sessions_fixture(&[("s-crash", "50")]);
        c.fail_retries = 1;
        *seam.agent_rc.borrow_mut() = 3;
        sweep(&seam, &c, &dir);
        assert_eq!(state::read_state_key(&dir, "s-crash", "state"), Some("failed".into()));
        sweep(&seam, &c, &dir);
        assert_eq!(seam.agent_calls.borrow().len(), 1, "a terminal failure is not re-fired by drift");
    }

    #[test_id(t0d2rfb)]
    #[test]
    fn list_shows_a_dash_for_an_unreadable_meter_never_a_zero() {
        let dir = testkit::TempDir::new("archivist-run");
        let projects = testkit::TempDir::new("archivist-projects");
        std::fs::create_dir_all(projects.join("p")).unwrap();
        std::fs::write(projects.join("p").join("sess-a.jsonl"), "x").unwrap();

        let mut c = cfg();
        c.run = dir.path().to_string_lossy().into_owned();
        c.token_projects = projects.path().to_string_lossy().into_owned();

        let seam = FakeSeam::new();
        let a_path = projects.join("p").join("sess-a.jsonl").to_string_lossy().into_owned();
        // The meter answered SP_CTX_NEXT (so the row is not dropped as unreadable) but
        // left SP_CTX_NOW/SP_CTX_TURNS blank.
        let mut env_a = std::collections::HashMap::new();
        env_a.insert("SP_CTX_NEXT".into(), "warn".into());
        seam.ctx_env.borrow_mut().insert(a_path, env_a);

        let out = list(&seam, &c, &dir);
        let row = out.lines().find(|l| l.starts_with("sess-a")).expect("sess-a row");
        let fields: Vec<&str> = row.split_whitespace().collect();
        // SESSION CONTEXT TURNS BAND DRIFT WOULD — band and drift are legitimately 0
        // here; CONTEXT and TURNS are the unreadable ones and must be "-", never "0".
        assert_eq!(fields[1], "-", "context column: {row}");
        assert_eq!(fields[2], "-", "turns column: {row}");
    }
}
