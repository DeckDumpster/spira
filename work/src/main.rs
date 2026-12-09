//! `work` — the dwarf-facing semantic layer client (design §3.5). Bound to one called
//! bead (`SPIRA_WORK_BEAD_ID`), it never takes the bead it acts on as an argument and it
//! never falls back to a direct database connection — see `work::build_request` for the
//! request-shaping and `SPIRA_LC_SOCKET` for the only channel this binary knows how to
//! reach the machine through. If that socket is unreachable this exits 2 ("cannot tell"),
//! the same code spira-lc's own CLI uses for the same reason: a caller that retries a
//! "cannot tell" is safe, one that retries a real refusal is not.
//!
//! There is no lifecycle switch (DESIGN.md §3, sp-v62vn): every verb goes to the socket.
//!
//! Deploys inert: nothing runs a dwarf through this yet (the dwarf.sh cutover bead,
//! sp-xethq, and the restricted unit environment this bead only provides — see
//! dwarf/src/restrict.rs, formerly spira/work-env.sh, retired sp-zpaq0).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::Command;
use std::time::Duration;
use work::help::{refusal, R};

const CANNOT_TELL: i32 = work::CANNOT_TELL;
const REFUSED: i32 = work::REFUSED;
// batch-job: a reply under batch load can lag seconds.
const REPLY_WAIT: Duration = Duration::from_secs(30);
// batch-job: a lane verb's broker-run tool is bounded at 300 s by the broker; wait just past it.
const TOOL_TIMEOUT: Duration = Duration::from_secs(310);

fn main() {
    spira_otel::metrics::process::begin_with("work", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(verb) = args.first().cloned() else {
        eprintln!(
            "usage: work <verb> [args...] (verbs: {}, {})",
            work::VERBS.join(", "),
            work::LOCAL_VERBS.join(", ")
        );
        {
            let code = CANNOT_TELL;
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    };
    let verb_args = args[1..].to_vec();
    spira_otel::metrics::process::operation(
        if work::VERBS.contains(&verb.as_str()) || work::LOCAL_VERBS.contains(&verb.as_str()) {
            &verb
        } else {
            "unknown"
        },
    );
    if let Some(t) = work::help::help_requested(&verb, &verb_args) {
        print!("{t}");
        {
            spira_otel::metrics::process::finish(0);
            std::process::exit(0)
        };
    }
    if verb == "prime" {
        print!("{}", work::help::prime());
        for w in unresolved_programs() {
            println!("\nwork prime: warning: {w}");
        }
        {
            spira_otel::metrics::process::finish(0);
            std::process::exit(0)
        };
    }
    if verb == "help" {
        let code = match verb_args.as_slice() {
            [v] => match work::help::help(v) {
                Ok(t) => {
                    print!("{t}");
                    0
                }
                Err(e) => {
                    eprintln!("{e}");
                    REFUSED
                }
            },
            _ => {
                eprintln!("{}", work::help::refusal(R::HelpUsage, "help", &[]));
                REFUSED
            }
        };
        {
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if verb == "statute-check" {
        {
            let code = statute_check(&verb_args);
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if verb == "review" {
        {
            let code = review(&verb_args);
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if verb == "law" {
        {
            let code = law(&verb_args);
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if verb == "checks" {
        {
            let code = checks(&verb_args, "checks");
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if verb == "test" {
        {
            let code = test(&verb_args);
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if work::LOCAL_VERBS.contains(&verb.as_str()) {
        {
            let code = crates(&verb_args);
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }

    // A lane verb (sp-st0mm) runs unbound too — a lane persona has no bead of its own — and
    // sends `-` in the bound slot; a bound verb refuses without a binding.
    let bound = match std::env::var("SPIRA_WORK_BEAD_ID") {
        Ok(b) if !b.is_empty() => b,
        _ if !work::needs_binding(&verb) => "-".to_string(),
        _ => {
            eprintln!("{}", refusal(R::NoBinding, "", &[]));
            {
                let code = CANNOT_TELL;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    };
    let actor = std::env::var("SPIRA_RUNE")
        .or_else(|_| std::env::var("SPIRA_WORK_ACTOR"))
        .unwrap_or_else(|_| "dwarf".to_string());
    // A lane verb never consults the prefix, so it never reads it and never fails on it.
    let prefix = if work::needs_binding(&verb) {
        match id_prefix() {
            Ok(p) => p,
            Err(code) => {
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            }
        }
    } else {
        String::new()
    };

    let mut red_tests = Vec::new();
    let base_red = if verb == "submit" {
        work::unit_red_on_base(&prefix, &verb_args).is_some()
    } else {
        false
    };
    if verb == "submit" && !checks_passed_at_tip() && {
        let (code, waived) = run_checks(&[], base_red, "submit");
        red_tests = waived;
        code != 0
    } {
        eprintln!("work submit: refused: the repository's done checks failed (output above) — fix them, commit, and run `work submit` again; `work checks` runs them alone");
        {
            let code = REFUSED;
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    }
    if verb == "submit" {
        if let Err(e) = scratch_gate() {
            eprintln!("{}", refusal(R::SubmitScratch, "submit", &[("err", &e)]));
            {
                let code = REFUSED;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    }

    if verb == "submit" {
        if let Err(e) = brief_gate() {
            eprintln!("{}", refusal(R::SubmitBrief, "submit", &[("err", &e)]));
            {
                let code = REFUSED;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    }

    if verb == "submit" {
        if let Err(e) = contract_gate() {
            if e.starts_with("not met ") {
                eprintln!("work submit: refused: the branch changes the repository's landing contract and leaves it unmet:\n{e}\nfix the contract files, commit, and run `work submit` again; `repo-contract check <repo> --tree .` shows every clause");
            } else {
                eprintln!("work submit: refused: the branch changes the repository's landing contract and it cannot be judged: {e}");
            }
            {
                let code = REFUSED;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    }

    if verb == "submit" {
        if let Err(e) = reads_gate() {
            eprintln!("{}", refusal(R::SubmitReads, "submit", &[("err", &e)]));
            {
                let code = REFUSED;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    }

    let tip = if verb == "submit" {
        std::env::current_dir()
            .ok()
            .and_then(|cwd| work::read_tip(&bound, &cwd))
    } else {
        None
    };

    let read_stdin = || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)
            .map(|_| s)
            .map_err(|e| e.to_string())
    };
    let collected = if verb == "mender" {
        work::collect_mender_body(&verb_args, read_stdin)
    } else {
        work::collect_body(
            &verb_args,
            |p| std::fs::read_to_string(p).map_err(|e| e.to_string()),
            read_stdin,
        )
    };
    let (verb_args, body) = match collected {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            {
                let code = REFUSED;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    };

    let verb_args = if verb == "pass-done" {
        match work::pass_done_args(&verb_args, std::env::var("SPIRA_DWARF").ok().as_deref()) {
            Ok(a) => a,
            Err(e) => {
                eprintln!("{e}");
                spira_otel::metrics::process::finish(REFUSED);
                std::process::exit(REFUSED)
            }
        }
    } else {
        verb_args
    };

    if verb == "stack-on" {
        let code = stack_on(&prefix, &bound, &verb_args, &actor);
        spira_otel::metrics::process::finish(code);
        std::process::exit(code)
    }

    let build_dir = if verb == "submit" {
        owned_build_dir()
    } else {
        None
    };
    let req = match work::build_request_in(
        &prefix,
        &bound,
        &verb,
        &verb_args,
        tip.as_deref(),
        &actor,
        body.as_deref(),
        build_dir.as_deref(),
    ) {
        Ok(mut r) => {
            if base_red {
                r.extend([work::UNIT_RED_TESTS.to_string(), red_tests.join(",")]);
            }
            r
        }
        Err(e) => {
            eprintln!("{e}");
            {
                let code = REFUSED;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    };

    // A harness tool (a groomer sweep, a queue step) reads the whole graph, and a filing verb
    // runs bead.sh; the broker bounds both at 300 s, so this client waits that long and no longer.
    let runs_tool = work::LANE_VERBS.contains(&verb.as_str())
        || matches!(
            verb.as_str(),
            "file-followup" | "split" | "submit" | "ack" | "verdict"
        );
    let wait = if runs_tool { TOOL_TIMEOUT } else { REPLY_WAIT };
    let asked = std::time::Instant::now();
    let answer = answered(&send, &req, wait);
    spira_otel::metrics::process::phase("reply", asked.elapsed().as_millis() as u64);
    match answer {
        Ok((code, out)) => {
            spira_store::lc_call::print_answer(code, &out);
            {
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
        Err(e) => {
            let code = report_unsent(e);
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        }
    }
}

/// `work stack-on <sibling-id>`: the service judges the sibling and names its tip; the tip is merged
/// into this worktree's own branch; the service then records the stack against that tip.
fn stack_on(prefix: &str, bound: &str, verb_args: &[String], actor: &str) -> i32 {
    let ask = |tip: Option<&str>| -> Result<(i32, String), i32> {
        let req =
            work::build_request(prefix, bound, "stack-on", verb_args, tip, actor).map_err(|e| {
                eprintln!("{e}");
                REFUSED
            })?;
        answered(&send, &req, REPLY_WAIT).map_err(report_unsent)
    };
    let (code, out) = match ask(None) {
        Ok(answer) => answer,
        Err(code) => return code,
    };
    let Some(sibling_tip) = out
        .lines()
        .find_map(|l| l.strip_prefix("stack-on-tip "))
        .map(str::trim)
        .filter(|_| code == 0)
    else {
        spira_store::lc_call::print_answer(code, &out);
        return code;
    };
    let sibling = verb_args.first().map(String::as_str).unwrap_or_default();
    let merged = std::env::current_dir()
        .map_err(|e| e.to_string())
        .and_then(|cwd| work::merge_sibling_tip(bound, sibling, sibling_tip, &cwd));
    if let Err(e) = merged {
        eprintln!("work stack-on: refused: {e}");
        return REFUSED;
    }
    match ask(Some(sibling_tip)) {
        Ok((code, out)) => {
            spira_store::lc_call::print_answer(code, &out);
            code
        }
        Err(code) => code,
    }
}

type Transport<'a> = &'a dyn Fn(&[String], Duration) -> Result<(i32, String), Unsent>;

/// Sends `req`; a queue receipt is followed to the recorded request's own answer, each poll a plain
/// read of its record so no request is held open meanwhile. Any other reply is returned as-is.
fn answered(send: Transport, req: &[String], wait: Duration) -> Result<(i32, String), Unsent> {
    use spira_store::lc_call::{
        queued_id, record_answer, record_timeout, RECORD_POLL, RECORD_WAIT,
    };
    let began = std::time::Instant::now();
    let (code, out) = send(req, wait)?;
    let id = match queued_id(&out) {
        Some(id) if code == 0 => id,
        _ => return Ok((code, out)),
    };
    let show = vec![
        "work-request".to_string(),
        "show".to_string(),
        id.to_string(),
    ];
    loop {
        let (code, out) = send(&show, REPLY_WAIT)?;
        if code != 0 {
            return Ok((code, out));
        }
        if let Some(answer) =
            record_answer(&out).map_err(|e| Unsent::Other(format!("request {id}: {e}")))?
        {
            return Ok(answer);
        }
        if began.elapsed() >= RECORD_WAIT {
            return Err(Unsent::Other(record_timeout(id)));
        }
        std::thread::sleep(RECORD_POLL); // waits-on: the scheduler finishing the recorded request; cap RECORD_WAIT
    }
}

/// `spira.id_prefix`, which every bound request is judged by. Unreadable or empty is reported
/// here and returned as the exit code.
fn id_prefix() -> Result<String, i32> {
    let why = match spira_config::process::cfg("SPIRA_ID_PREFIX") {
        Ok(p) if !p.is_empty() => return Ok(p),
        Ok(_) => "SPIRA_ID_PREFIX is empty".to_string(),
        Err(e) => e,
    };
    eprintln!("{}", refusal(R::IdPrefix, "", &[("err", &why)]));
    Err(CANNOT_TELL)
}

/// The build directory this session owns: `CARGO_TARGET_DIR` when it is one under the configured base.
fn owned_build_dir() -> Option<String> {
    spira_config::build_dir::owned(
        std::env::var_os("CARGO_TARGET_DIR"),
        &spira_config::build_dir::configured_bases(),
    )
    .map(|p| p.to_string_lossy().into_owned())
}

/// One request through the store's shared client, which sends it again through a restart. No
/// same-user fallback exists here — see this file's module doc for why that absence is the point.
fn send(argv: &[String], wait: Duration) -> Result<(i32, String), Unsent> {
    send_to(
        std::path::Path::new(&spira_config::process::cfg("SPIRA_LC_SOCKET")?),
        argv,
        wait,
    )
}

fn send_to(
    socket: &std::path::Path,
    argv: &[String],
    wait: Duration,
) -> Result<(i32, String), Unsent> {
    use spira_store::lc_call::{connect_within, exchange_once, retrying_resent, Fail};
    let began = std::time::Instant::now();
    retrying_resent(argv, socket, wait, Duration::MAX, |limit| {
        exchange_once(connect_within(socket, limit)?, argv, None)
    })
    .map(|r| (r.code, r.out))
    .map_err(|f| match f {
        Fail::NotRunning(why) => Unsent::NotRunning {
            waited_secs: began.elapsed().as_secs(),
            why,
        },
        f => Unsent::Other(f.into_text()),
    })
}

/// Why a request got no answer: no store answered the socket (nothing was sent), or anything else.
#[derive(Debug)]
enum Unsent {
    NotRunning { waited_secs: u64, why: String },
    Other(String),
}

impl std::fmt::Display for Unsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsent::NotRunning { why, .. } => f.write_str(why),
            Unsent::Other(e) => f.write_str(e),
        }
    }
}

impl From<String> for Unsent {
    fn from(e: String) -> Self {
        Unsent::Other(e)
    }
}

/// Reports an unanswered request and returns the exit code.
fn report_unsent(e: Unsent) -> i32 {
    match e {
        Unsent::NotRunning { waited_secs, why } => eprintln!(
            "work: {why}\n{}",
            refusal(
                R::StoreNotRunning,
                "",
                &[("secs", &waited_secs.to_string())]
            )
        ),
        Unsent::Other(e) => eprintln!("{}", refusal(R::SocketUnreachable, "", &[("err", &e)])),
    }
    CANNOT_TELL
}

/// `work statute-check -` (plan on stdin) or `work statute-check "<plan>"`: runs the statute
/// check on a builder's plan. A plan with no governed decision records nothing; otherwise the
/// full text of every statute returned is printed and the plan and slugs are recorded on the
/// bound bead as a note.
fn statute_check(args: &[String]) -> i32 {
    let plan = match args {
        [a] if a == "-" => {
            let mut s = String::new();
            if let Err(e) = std::io::stdin().read_to_string(&mut s) {
                eprintln!(
                    "{}",
                    refusal(R::StatuteStdin, "statute-check", &[("err", &e.to_string())])
                );
                return REFUSED;
            }
            s
        }
        [a] => a.clone(),
        _ => {
            eprintln!("{}", refusal(R::StatuteUsage, "statute-check", &[]));
            return REFUSED;
        }
    };
    let bound = match std::env::var("SPIRA_WORK_BEAD_ID") {
        Ok(b) if !b.is_empty() => b,
        _ => {
            eprintln!("{}", refusal(R::NoBinding, "", &[]));
            return CANNOT_TELL;
        }
    };
    let cfg = |k: &str| spira_config::process::cfg(k);
    let (guards, dir) = match (cfg("SPIRA_STATUTE_GUARDS"), cfg("SPIRA_STATUTE_DIR")) {
        (Ok(g), Ok(d)) if !g.is_empty() && !d.is_empty() => (g, d),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!(
                "{}",
                refusal(R::StatuteConfig, "statute-check", &[("err", &e)])
            );
            return REFUSED;
        }
        _ => {
            eprintln!("{}", refusal(R::StatuteConfigUnset, "statute-check", &[]));
            return REFUSED;
        }
    };
    let registry = match std::fs::read_to_string(&guards) {
        Ok(r) => r,
        Err(e) => {
            eprintln!(
                "{}",
                refusal(
                    R::StatuteRegistry,
                    "statute-check",
                    &[("path", &guards), ("err", &e.to_string())]
                )
            );
            return REFUSED;
        }
    };
    let text_of = |slug: &str| {
        std::fs::read_to_string(std::path::Path::new(&dir).join(format!("{slug}.txt"))).ok()
    };
    let (out, note) = match work::statute_check_report(&registry, &plan, text_of) {
        Ok(None) => {
            println!("work statute-check: the plan makes no governed decision; no check owed");
            return 0;
        }
        Ok(Some(r)) => r,
        Err(e) => {
            eprintln!(
                "{}",
                refusal(R::StatuteReport, "statute-check", &[("err", &e)])
            );
            return REFUSED;
        }
    };
    let actor = std::env::var("SPIRA_RUNE")
        .or_else(|_| std::env::var("SPIRA_WORK_ACTOR"))
        .unwrap_or_else(|_| "dwarf".to_string());
    let prefix = match id_prefix() {
        Ok(p) => p,
        Err(code) => return code,
    };
    let req = match work::build_request_with_body(
        &prefix,
        &bound,
        "note",
        &["-".to_string()],
        None,
        &actor,
        Some(&note),
    ) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return REFUSED;
        }
    };
    match send(&req, REPLY_WAIT) {
        Ok((0, _)) => {}
        Ok((code, o)) => {
            eprintln!(
                "{}",
                refusal(
                    R::StatuteNoteNotRecorded,
                    "statute-check",
                    &[("code", &code.to_string()), ("err", o.trim())]
                )
            );
            return code;
        }
        Err(e) => return report_unsent(e),
    }
    print!("{out}");
    println!("Read every statute above in full before writing code. If one forbids the plan, change the plan or `work ask` with a default. The check is recorded on the bead.");
    0
}

/// `work crates [<base>]`: the `-p` words for the worktree's diff against `<base>` (default
/// `local/main`) — touched crates plus direct dependents. Append them to `cargo build`,
/// `check` or `test`; empty output means nothing buildable changed.
fn crates(args: &[String]) -> i32 {
    let base = args.first().map(String::as_str).unwrap_or("local/main");
    let Some(diff) = diff_against(base) else {
        eprintln!("{}", refusal(R::CratesGit, "crates", &[("base", base)]));
        return REFUSED;
    };
    let meta = match cargo_metadata("crates") {
        Ok(m) => m,
        Err(why) => {
            eprintln!("{why}");
            return REFUSED;
        }
    };
    match work::crates_selection(&diff, &meta) {
        Ok(c) => {
            println!("{}", work::crates_words(&c));
            0
        }
        Err(e) => {
            eprintln!("{}", refusal(R::CratesSelect, "crates", &[("err", &e)]));
            REFUSED
        }
    }
}

fn diff_against(base: &str) -> Option<Vec<u8>> {
    let o = spira_config::bounded::bounded("git")
        .args([
            "diff",
            "--raw",
            "-z",
            "--no-renames",
            &format!("{base}...HEAD"),
        ])
        .output();
    o.ok().filter(|o| o.status.success()).map(|o| o.stdout)
}

/// The workspace as cargo reports it, or `verb`'s refusal saying why cargo did not.
fn cargo_metadata(verb: &str) -> Result<String, String> {
    use spira_config::bounded::{bounded, CALL_TIMEOUT_SECS, EXIT_DEADLINE};
    let o = bounded("cargo")
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| refusal(R::CargoNotRun, verb, &[("err", &e.to_string())]))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    let status = o.status.code().unwrap_or(-1);
    let why = match status {
        EXIT_DEADLINE => refusal(R::CargoCut, verb, &[("secs", CALL_TIMEOUT_SECS)]),
        126 | 127 => refusal(
            R::CargoNotRun,
            verb,
            &[("err", &format!("exit status {status}"))],
        ),
        _ => refusal(R::CargoFailed, verb, &[("status", &status.to_string())]),
    };
    let mut why = format!("{why}\n{}", String::from_utf8_lossy(&o.stderr));
    if why.ends_with('\n') {
        why.pop();
    }
    Err(why)
}

/// `timeout`'s code for a deadline.
const COMPILE_CUT: i32 = 124;

/// Held while a compile step runs, so no clock that leaves compiles out counts it.
struct Marks {
    _session: Option<spira_config::compile_clock::Compiling>,
    _row: Option<RowCompile>,
}

fn mark_compile(row: bool) -> Marks {
    Marks {
        _session: mark_session(),
        _row: row.then(|| RowCompile::begin(None)).flatten(),
    }
}

/// A mender's compile, left out of the deadline of the failure it mends. The service stamps both
/// ends, and ends it itself if this process goes without saying.
struct RowCompile {
    bound: String,
    start: u64,
    /// Set when the run held this open passed every test; the row records a check only then.
    green: bool,
}

/// A whole-crate run's crate directories and the commit of the clean tree it ran on.
struct CheckOf {
    crates: Vec<String>,
    head: String,
}

impl RowCompile {
    fn begin(check: Option<&CheckOf>) -> Option<RowCompile> {
        use spira_config::admission::{Procs, RealProcs};
        let persona = std::env::var("SPIRA_RUNE").or_else(|_| std::env::var("SPIRA_WORK_ACTOR"));
        if persona.ok()? != "mender" {
            return None;
        }
        let bound = std::env::var("SPIRA_WORK_BEAD_ID").ok()?;
        let start = RealProcs.start_of(std::process::id())?;
        // Built only once the row took the begin: dropping it sends the end.
        let extra = check.map_or(Vec::new(), |c| {
            [
                "--check",
                "--crates",
                &c.crates.join(","),
                "--head",
                &c.head,
            ]
            .map(String::from)
            .to_vec()
        });
        if !say(&bound, start, "begin", &extra) {
            return None;
        }
        Some(RowCompile {
            bound,
            start,
            green: false,
        })
    }
}

fn say(bound: &str, start: u64, edge: &str, extra: &[String]) -> bool {
    let mut req: Vec<String> = [
        "work",
        bound,
        "compile",
        edge,
        "--pid",
        &std::process::id().to_string(),
        "--start",
        &start.to_string(),
    ]
    .map(String::from)
    .to_vec();
    req.extend(extra.iter().cloned());
    req.extend(["--actor", "mender"].map(String::from));
    let why = match send(&req, REPLY_WAIT) {
        Ok((0, _)) => return true,
        Ok((_, out)) => out,
        Err(e) => e.to_string(),
    };
    eprintln!("work test: the mending deadline was not told this compile's {edge}: {why}");
    false
}

/// An end the row never hears leaves the tests that follow uncounted, so it is sent again.
const END_SENDS: u32 = 5;
const END_PAUSE: Duration = Duration::from_secs(1);

impl Drop for RowCompile {
    fn drop(&mut self) {
        let extra = if self.green {
            vec!["--green".to_string()]
        } else {
            Vec::new()
        };
        for sent in 1..=END_SENDS {
            if say(&self.bound, self.start, "end", &extra) || sent == END_SENDS {
                return;
            }
            std::thread::sleep(END_PAUSE);
        }
    }
}

/// Tells the session this runs in, if it has a cap, that a compile is running.
fn mark_session() -> Option<spira_config::compile_clock::Compiling> {
    let marks = std::env::var_os(spira_config::compile_clock::DIR_ENV)?;
    spira_config::compile_clock::begin(std::path::Path::new(&marks))
        .inspect_err(|e| eprintln!("work test: this compile counts against the session's cap: {e}"))
        .ok()
}

/// `work test [cargo test args]`: `work::test_plan`'s commands, each under the worktree's test
/// sandbox. The first that fails ends the run with its code.
fn test(args: &[String]) -> i32 {
    use std::sync::mpsc::RecvTimeoutError;
    let refuse = |id: R, vars: &[(&str, &str)]| {
        eprintln!("{}", refusal(id, "test", vars));
        REFUSED
    };
    let Some(root) = git_line(&["rev-parse", "--show-toplevel"]) else {
        return refuse(R::TestWorktree, &[]);
    };
    let hang = match work::compile_hang_guard(spira_config::process::cfg) {
        Ok(h) => h,
        Err(e) => return refuse(R::TestDeadline, &[("err", &e)]),
    };
    let meta = match cargo_metadata("test") {
        Ok(m) => m,
        Err(why) => {
            eprintln!("{why}");
            return REFUSED;
        }
    };
    let members = match gate::compose::parse_metadata(&meta) {
        Ok(m) => m,
        Err(e) => return refuse(R::TestSelect, &[("err", &e)]),
    };
    let mut selection = Vec::new();
    if work::named_packages(args).is_empty() {
        let base = work::CHECKS_BASE;
        let Some(diff) = diff_against(base) else {
            return refuse(R::TestGit, &[("base", base)]);
        };
        selection = match work::crates_selection(&diff, &meta) {
            Ok(c) => c,
            Err(e) => return refuse(R::TestSelect, &[("err", &e)]),
        };
    }
    let plan = match work::test_plan(args, &members, &selection) {
        Ok(p) => p,
        Err(flag) => return refuse(R::TestWorkspace, &[("flag", &flag)]),
    };
    if plan.is_empty() {
        println!("work test: no crate with tests is selected — nothing to run");
        return 0;
    }
    let deadlines = match work::TestDeadlines::read(spira_config::process::cfg) {
        Ok(d) => d,
        Err(e) => return refuse(R::TestDeadline, &[("err", &e)]),
    };
    let root = std::path::Path::new(&root);
    let config = work::check_target(std::env::var_os("CARGO_TARGET_DIR"), root)
        .join("work-test-nextest.toml");
    if let Err(e) = config
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            std::fs::write(
                &config,
                deadlines.config(members.iter().any(|m| m.test_wrapper)),
            )
        })
    {
        return refuse(
            R::TestRunner,
            &[("err", &format!("{}: {e}", config.display()))],
        );
    }
    let runner = root.join("tools/test-sandbox/runner");
    let mut check = check_of(args, &members).and_then(|c| RowCompile::begin(Some(&c)));
    let per_command_row = check.is_none();
    let ran = work::run_plan(&plan, |command| {
        let argv = work::nextest_words(command, &config);
        println!(
            "work test: {} --around {}",
            runner.display(),
            argv.join(" ")
        );
        // batch-job: the compile is bounded by the hang guard below, a test by its own deadline.
        let mut child = spira_config::bounded::bounded_for(&runner, "0")
            .arg("--around")
            .args(&argv)
            .current_dir(root)
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let began = std::time::Instant::now();
        let (send, lines) = std::sync::mpsc::channel();
        if let Some(err) = child.stderr.take() {
            // Lossy: a reader that stopped at a non-UTF-8 line would leave the compile unguarded.
            std::thread::spawn(move || {
                std::io::BufRead::split(std::io::BufReader::new(err), b'\n')
                    .map_while(Result::ok)
                    .try_for_each(|line| send.send(String::from_utf8_lossy(&line).into_owned()))
            });
        } else {
            drop(send);
        }
        let mut log = String::new();
        let mut compiling = true;
        let mut mark = Some(mark_compile(per_command_row));
        loop {
            let line = if compiling {
                // Read the clock first: a compile that never stops printing is still cut.
                match hang.checked_sub(began.elapsed()) {
                    Some(left) => lines.recv_timeout(left),
                    None => Err(RecvTimeoutError::Timeout),
                }
            } else {
                lines.recv().map_err(|_| RecvTimeoutError::Disconnected)
            };
            match line {
                Ok(line) => {
                    eprintln!("{line}");
                    compiling = compiling && !work::ends_compile(command, &line);
                    mark = mark.filter(|_| compiling);
                    log.push_str(&line);
                    log.push('\n');
                }
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {
                    child.kill_tree();
                    child.wait()?;
                    eprintln!(
                        "work test: {} was still running after {} seconds, at the hang guard {} = {}; it was ended and no test ran",
                        work::compile_step(command),
                        began.elapsed().as_secs(),
                        work::COMPILE_HANG_KEY,
                        hang.as_secs()
                    );
                    return Ok(COMPILE_CUT);
                }
            }
        }
        let status = child.wait()?;
        drop(mark);
        let ended = work::ended_at_deadline(&log, &deadlines);
        ended.iter().for_each(|l| eprintln!("{l}"));
        Ok::<_, std::io::Error>(
            status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
        )
    });
    if let Some(c) = &mut check {
        c.green = matches!(ran, Ok(0));
    }
    drop(check);
    ran.unwrap_or_else(|e| refuse(R::TestRunner, &[("err", &e.to_string())]))
}

/// The whole-crate run `args` make, when it is a mender's and its tree is a clean commit: only
/// such a run can be recorded as a check of the mend.
fn check_of(args: &[String], members: &[gate::compose::Member]) -> Option<CheckOf> {
    let crates = work::whole_crates(args, members)?;
    if !git_line(&["status", "--porcelain", "--untracked-files=no"])?.is_empty() {
        eprintln!("work test: the tree has uncommitted changes, so this run is not recorded as a check of the mend");
        return None;
    }
    Some(CheckOf {
        crates,
        head: git_line(&["rev-parse", "HEAD"])?,
    })
}

/// `work review`: the bound bead's text and the branch diff, read by one reviewer session.
fn review(args: &[String]) -> i32 {
    let opts = match work::review::parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{}", refusal(R::ReviewArgs, "review", &[("err", &e)]));
            return REFUSED;
        }
    };
    let bound = match std::env::var("SPIRA_WORK_BEAD_ID") {
        Ok(b) if !b.is_empty() => b,
        _ => {
            eprintln!("{}", refusal(R::NoBinding, "", &[]));
            return CANNOT_TELL;
        }
    };
    let actor = std::env::var("SPIRA_RUNE")
        .or_else(|_| std::env::var("SPIRA_WORK_ACTOR"))
        .unwrap_or_else(|_| "dwarf".to_string());
    let prefix = match id_prefix() {
        Ok(p) => p,
        Err(code) => return code,
    };
    let req = match work::build_request_with_body(&prefix, &bound, "show", &[], None, &actor, None)
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            return REFUSED;
        }
    };
    let item = match send(&req, REPLY_WAIT) {
        Ok((0, o)) => o,
        Ok((code, o)) => {
            eprintln!(
                "{}",
                refusal(
                    R::ReviewShow,
                    "review",
                    &[("code", &code.to_string()), ("err", o.trim())]
                )
            );
            return code;
        }
        Err(e) => return report_unsent(e),
    };
    let diff = match spira_config::bounded::bounded("git")
        .args(["diff", &format!("{}...HEAD", opts.base)])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => {
            eprintln!(
                "{}",
                refusal(R::ReviewGit, "review", &[("base", &opts.base)])
            );
            return REFUSED;
        }
    };
    let cfg = |k: &str| spira_config::process::cfg(k);
    let persona = std::env::var("SPIRA_RUNE")
        .ok()
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "builder".to_string());
    let (agent, model) = match (
        cfg("SPIRA_AGENT"),
        spira_config::process::spec().and_then(|t| work::review::persona_model(&persona, &t)),
    ) {
        (Ok(a), Ok(m)) if !a.is_empty() => (a, m),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("{}", refusal(R::ReviewConfig, "review", &[("err", &e)]));
            return REFUSED;
        }
        _ => {
            eprintln!("{}", refusal(R::ReviewAgentUnset, "review", &[]));
            return REFUSED;
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let secs = opts.timeout.as_secs();
    let agent = work::trusted::resolve(&agent, &work::trusted::process_dirs(true))
        .map(|p| p.display().to_string())
        .unwrap_or(agent);
    match work::review::run(
        &agent,
        &work::review::agent_argv(&model),
        &work::review::input(&item, &diff),
        &cwd,
        opts.timeout,
    ) {
        Ok((outcome, transcript)) => {
            let verdict = match &outcome {
                work::review::Outcome::Findings(f) => f.as_str(),
                _ => "",
            };
            match cfg("SPIRA_RUN").and_then(|r| {
                work::review::keep(std::path::Path::new(&r), &bound, &transcript, verdict)
            }) {
                Ok(p) => eprintln!("work review: transcript kept at {}", p.display()),
                Err(e) => eprintln!("work review: {e}"),
            }
            match outcome {
                work::review::Outcome::Findings(f) => {
                    println!("{}", f.trim_end());
                    0
                }
                work::review::Outcome::TimedOut => {
                    eprintln!(
                        "{}",
                        refusal(R::ReviewTimedOut, "review", &[("secs", &secs.to_string())])
                    );
                    work::review::TIMED_OUT
                }
                work::review::Outcome::Failed(e) => {
                    eprintln!("{}", refusal(R::ReviewFailed, "review", &[("err", &e)]));
                    REFUSED
                }
            }
        }
        Err(e) => {
            eprintln!("{}", refusal(R::ReviewFailed, "review", &[("err", &e)]));
            REFUSED
        }
    }
}

/// `work law [<part> | <part>.<n> | §<part>.<n> | <slug>]`: reads the statute book in the configured
/// wiki checkout; no store, no socket.
fn law(args: &[String]) -> i32 {
    if args.len() > 1 {
        eprintln!("{}", refusal(R::LawUsage, "law", &[]));
        return REFUSED;
    }
    let book = match rule::code::book_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{}", refusal(R::LawNotFound, "law", &[("err", &e)]));
            return REFUSED;
        }
    };
    match work::law_view(&book, args.first().map(String::as_str)) {
        Ok(text) => {
            print!("{text}");
            0
        }
        Err((msg, list)) => {
            eprintln!("{}", refusal(R::LawNotFound, "law", &[("err", &msg)]));
            print!("{list}");
            REFUSED
        }
    }
}

/// Refuses a submit whose branch adds a session-scratch path against its landing ref, in any
/// repository; an unresolvable landing ref or unreadable diff refuses.
fn scratch_gate() -> Result<(), String> {
    let common = git_line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok_or("cannot read the git dir")?;
    let checkout = std::path::Path::new(&common)
        .parent()
        .ok_or("cannot find the checkout")?;
    let reg =
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), checkout);
    let land = spira_config::repos::landref(&reg, &checkout.to_string_lossy()).ok_or(
        "the landing ref cannot be resolved, so the branch cannot be checked for session scratch",
    )?;
    let root = git_line(&["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
    work::scratch::gate(std::path::Path::new(&root), &land)
}

/// Refuses a submit, in any repository, whose branch changes the product brief; an unresolvable
/// landing ref or unreadable diff refuses.
fn brief_gate() -> Result<(), String> {
    let common = git_line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok_or("cannot read the git dir")?;
    let checkout = std::path::Path::new(&common)
        .parent()
        .ok_or("cannot find the checkout")?;
    let reg =
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), checkout);
    let land = spira_config::repos::landref(&reg, &checkout.to_string_lossy()).ok_or("the landing ref cannot be resolved, so the branch cannot be checked for a change to the product brief")?;
    let root = git_line(&["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
    work::brief::gate(std::path::Path::new(&root), &land)
}

/// Refuses a submit to the home repository whose branch removes something the active release
/// reads; a release or landing ref that cannot be identified refuses.
fn reads_gate() -> Result<(), String> {
    let root = git_line(&["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
    let common = git_line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok_or("cannot read the git dir")?;
    let checkout = std::path::Path::new(&common)
        .parent()
        .ok_or("cannot find the checkout")?;
    let reg =
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), checkout);
    let checkout = checkout.to_string_lossy();
    if reg.name_at(&checkout).as_deref() != Some(reg.home_repo()) {
        return Ok(());
    }
    let land = spira_config::repos::landref(&reg, &checkout).ok_or("the landing ref cannot be resolved, so the branch cannot be checked for removals the active release reads")?;
    let root = std::path::Path::new(&root);
    let release = std::env::var(spira_config::RELEASE_ENV).ok();
    if work::reads::release_of_another_repository(release.as_deref(), reg.home_repo()) {
        return Ok(());
    }
    let sha = work::reads::release_commit(root, release.as_deref())?;
    work::reads::gate(root, &land, &sha)
}

/// Refuses a submit to a non-home repository whose diff against its landing ref edits a contract
/// file and leaves the environment or deploy clause not met on this worktree.
fn contract_gate() -> Result<(), String> {
    let root = git_line(&["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
    let common = git_line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok_or("cannot read the git dir")?;
    let Some(checkout) = std::path::Path::new(&common).parent() else {
        return Ok(());
    };
    let reg =
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), checkout);
    let checkout = checkout.to_string_lossy();
    let (Some(name), Some(land)) = (
        reg.name_at(&checkout),
        spira_config::repos::landref(&reg, &checkout),
    ) else {
        return Ok(());
    };
    if name == reg.home_repo() {
        return Ok(());
    }
    let changed: Vec<String> = git_line(&[
        "diff",
        "--name-only",
        "--no-renames",
        &format!("{land}...HEAD"),
    ])
    .map(|o| o.lines().map(String::from).collect())
    .unwrap_or_default();
    if !work::contract::touches_contract(&changed) {
        return Ok(());
    }
    let dirs = work::trusted::process_dirs(false);
    let exe = work::trusted::resolve("repo-contract", &dirs)
        .ok_or("repo-contract is not on the release's bin/; cannot judge the contract")?;
    let out = spira_config::bounded::bounded_for(exe, "3600")
        .args([
            "check",
            &name,
            "--tree",
            &root,
            "--clauses",
            work::contract::FENCE_CLAUSES,
        ])
        .output()
        .map_err(|e| format!("cannot run repo-contract: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    match work::contract::refusal(out.status.code(), &stdout) {
        Some(e) => Err(e),
        None => {
            if out.status.code() != Some(0) {
                eprintln!(
                    "work submit: warning: repo-contract could not tell: {}{}",
                    stdout.trim(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok(())
        }
    }
}

/// `work checks [--list]`: the repository's `[[check]]` rows from `.spira/checks.toml`, run in
/// order from the worktree root. Every row runs; the exit is non-zero if any failed.
fn checks(args: &[String], via: &str) -> i32 {
    run_checks(args, false, via).0
}

/// [`checks`], with the failing test names of every red row deferred to the `gate` when
/// `base_red` waives it (a submit naming the bead that records the base red).
fn run_checks(args: &[String], base_red: bool, via: &str) -> (i32, Vec<String>) {
    let list_only = match args {
        [] => false,
        [a] if a == "--list" => true,
        _ => {
            eprintln!("{}", refusal(R::ChecksUsage, "checks", &[]));
            return (REFUSED, Vec::new());
        }
    };
    let root = match spira_config::bounded::bounded("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => {
            eprintln!("{}", refusal(R::ChecksGit, "checks", &[]));
            return (REFUSED, Vec::new());
        }
    };
    let root = std::path::Path::new(&root);
    let rows = match work::declared_rows(root) {
        Ok(r) => r,
        Err(e) => {
            eprintln!(
                "{}",
                refusal(R::ChecksConfig, "checks", &[("err", &e.to_string())])
            );
            return (REFUSED, Vec::new());
        }
    };
    if rows.is_empty() {
        println!("work checks: this repository declares no [[check]] rows");
        return (0, Vec::new());
    }
    let shell = if list_only {
        Ok(None)
    } else {
        flake_shell(root)
    };
    let mut failed = Vec::new();
    let mut deferred = false;
    let mut waived_tests = Vec::new();
    let branch = git_line(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let mut selected: Option<work::Affected> = None;
    let log = RowLog::open(root, via);
    for row in &rows {
        if list_only {
            println!("{}: {} (budget {} ms)", row.name, row.run, row.budget_ms);
            continue;
        }
        println!("== {}: {}", row.name, row.run);
        let none = work::Affected::Crates(Vec::new());
        let scope = if row.run.contains(work::AFFECTED) {
            &*selected.get_or_insert_with(|| affected_scope(work::CHECKS_BASE))
        } else {
            &none
        };
        let record_file = log.record_file(&row.name);
        let _ = std::fs::remove_file(&record_file);
        log.open_ledger();
        let started = std::time::Instant::now();
        let argv = work::check_argv(&row.run, scope, &branch, &record_file);
        let Some(argv) = argv else {
            println!(
                "-- {}: ok (the diff affects no crate; nothing to check)",
                row.name
            );
            continue;
        };
        let shell = match &shell {
            Ok(s) => s.as_ref(),
            Err(e) => {
                println!(
                    "-- {}: FAIL (cannot enter the repository's dev shell: {e})",
                    row.name
                );
                failed.push(row.name.clone());
                log.row(row, None, started.elapsed().as_secs(), &record_file);
                continue;
            }
        };
        if shell.is_some() || argv != work::done_argv(&row.run) || row.run.contains("{branch}") {
            let within = shell
                .map(|s| format!("   in: flake dev shell ({})", s.key))
                .unwrap_or_default();
            println!("runs: {}{within}", argv.join(" "));
        }
        let Some((prog, rest)) = argv.split_first() else {
            println!("-- {}: FAIL (empty run)", row.name);
            failed.push(row.name.clone());
            log.row(row, None, started.elapsed().as_secs(), &record_file);
            continue;
        };
        let dirs = work::row_dirs(shell, work::trusted::process_dirs(false));
        let exe = match &row.build {
            Some(pkg) => match build_from_worktree(root, pkg, &dirs, shell, row.budget_ms) {
                Ok(path) => {
                    println!("built from worktree: {}", path.display());
                    path
                }
                Err(e) => {
                    println!(
                        "-- {}: FAIL (cannot build {pkg} from this worktree: {e})",
                        row.name
                    );
                    failed.push(row.name.clone());
                    log.row(row, None, started.elapsed().as_secs(), &record_file);
                    continue;
                }
            },
            None => match work::row_program(root, prog, shell, &dirs) {
                Ok(p) => {
                    println!("resolved: {}", p.display());
                    p
                }
                Err(why) => {
                    println!("-- {}: FAIL ({why})", row.name);
                    failed.push(row.name.clone());
                    log.row(row, None, started.elapsed().as_secs(), &record_file);
                    continue;
                }
            },
        };
        let applying = work::apply::applies(&row.run);
        if let Some(e) = applying.then(|| work::apply::ready(root).err()).flatten() {
            println!("-- {}: FAIL ({e})", row.name);
            failed.push(row.name.clone());
            log.row(row, None, started.elapsed().as_secs(), &record_file);
            continue;
        }
        let ran_from = std::time::Instant::now();
        let path_env = work::trusted::join_path(&dirs);
        let shell_vars = work::row_vars(shell, &log.bead);
        let out = if prog == "cargo" {
            let timeout = work::trusted::resolve("timeout", &work::trusted::process_dirs(false))
                .unwrap_or_else(|| std::path::PathBuf::from("timeout"));
            let deadline =
                std::time::Instant::now() + std::time::Duration::from_millis(row.budget_ms);
            let cargo = |argv: &[String]| {
                // What is left of the row's budget; `timeout 0` would be no limit at all.
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                // batch-job: bounded by the row's budget through `timeout`
                let out = Command::new(&timeout)
                    .arg(left.as_secs_f64().ceil().max(1.0).to_string())
                    .arg(&exe)
                    .args(argv.iter().skip(1))
                    .envs(shell_vars.iter().map(|(k, v)| (k, v)))
                    .env("PATH", &path_env)
                    .current_dir(root)
                    .output()?;
                gate::units::record(&log.target, &String::from_utf8_lossy(&out.stdout));
                Ok::<_, std::io::Error>(out)
            };
            run_cargo_row(root, row, &argv, scope, cargo)
        } else {
            work::run_row(
                &exe,
                rest,
                root,
                std::ffi::OsStr::new(&path_env),
                &shell_vars,
                row.budget_ms,
            )
        };
        match out {
            Ok(o) => {
                print!("{}", String::from_utf8_lossy(&o.stdout));
                let err = String::from_utf8_lossy(&o.stderr);
                eprint!("{err}");
                log.row(
                    row,
                    o.status.code(),
                    ran_from.elapsed().as_secs(),
                    &record_file,
                );
                // A run cut at its budget has not verified what it wrote, so none of it is committed.
                if applying && !work::cut_at_budget(o.status.code()) {
                    match work::apply::commit(root, &log.bead, &row.name) {
                        Ok(paths) if paths.is_empty() => {}
                        Ok(paths) => {
                            println!("committed: the fixes to {}", paths.join(", "));
                            selected = None;
                        }
                        Err(e) => {
                            println!("-- {}: FAIL ({e})", row.name);
                            failed.push(row.name.clone());
                            continue;
                        }
                    }
                }
                let stdout = String::from_utf8_lossy(&o.stdout);
                match work::row_outcome(o.status.code().unwrap_or(-1), row.deferred_to.as_deref()) {
                    work::Outcome::Ok => println!("-- {}: ok", row.name),
                    work::Outcome::Deferred => {
                        let stage = row.deferred_to.as_deref().unwrap_or_default();
                        let crates = if stage == "gate" {
                            format!(": {}", selected_crates(work::CHECKS_BASE).join(" "))
                        } else {
                            String::new()
                        };
                        println!(
                            "-- {}: deferred to the {stage} (cut at its {} ms budget){crates}",
                            row.name, row.budget_ms
                        );
                        deferred = true;
                    }
                    work::Outcome::Fail => {
                        let tests = work::failing_tests(&stdout);
                        if row.deferred_to.as_deref() == Some("gate")
                            && base_red
                            && !tests.is_empty()
                        {
                            println!("-- {}: FAIL ({}) — waived: the red is recorded on the base (--unit-red-on-base)", row.name, o.status);
                            waived_tests.extend(tests);
                            deferred = true;
                        } else {
                            let exit = if row.deferred_to.as_deref() == Some("gate") {
                                " — if the same tests are red on the base, file a bead recording it and run `work submit --unit-red-on-base <bead-id>`"
                            } else {
                                ""
                            };
                            println!("-- {}: FAIL ({}){exit}", row.name, o.status);
                            failed.push(row.name.clone());
                        }
                    }
                }
            }
            Err(e) => {
                println!("-- {}: FAIL (could not run: {e})", row.name);
                failed.push(row.name.clone());
                log.row(row, None, started.elapsed().as_secs(), &record_file);
            }
        }
    }
    if failed.is_empty() {
        if !list_only && !deferred {
            record_checks_pass();
        }
        (0, waived_tests)
    } else {
        eprintln!("work checks: failed: {}", failed.join(", "));
        (REFUSED, Vec::new())
    }
}

/// A cargo row's run: as declared, except that a clippy row that fixes and has already run in this
/// build directory reuses what it holds ([`work::reuse`]).
fn run_cargo_row(
    root: &std::path::Path,
    row: &habits::config::Check,
    argv: &[String],
    scope: &work::Affected,
    mut cargo: impl FnMut(&[String]) -> std::io::Result<std::process::Output>,
) -> std::io::Result<std::process::Output> {
    let (work::Affected::Crates(selected) | work::Affected::Workspace(selected)) = scope;
    if selected.is_empty() || !work::reuse::applies(argv) {
        return cargo(argv);
    }
    let target = work::check_target(std::env::var_os("CARGO_TARGET_DIR"), root);
    let marker = format!("spira-linted-{}", row.name);
    let first = !target.join(&marker).exists();
    gate::units::forget_unlinted(&target, &marker, selected)?;
    let mut out = match first {
        true => cargo(&work::reuse::fixing(argv)),
        false => work::reuse::repeat(root, argv, selected, cargo),
    }?;
    // The findings are rendered on stderr; stdout holds only what was built.
    out.stdout.clear();
    Ok(out)
}

/// Where a `work checks` run leaves what each row cost and decided: a line in `<run>/checks.log`
/// and a few metrics. Neither can change the run's output or exit; a missing run directory or
/// metrics endpoint leaves that half unwritten.
struct RowLog {
    via: String,
    git_dir: std::path::PathBuf,
    /// The build directory, whose ledger the row's compiling steps append to.
    target: std::path::PathBuf,
    run: Option<std::path::PathBuf>,
    repo: String,
    branch: String,
    bead: String,
    sink: spira_otel::metrics::MetricsSink,
}

impl RowLog {
    fn open(root: &std::path::Path, via: &str) -> RowLog {
        let git_dir = std::path::Path::new(root)
            .join(git_line(&["rev-parse", "--git-dir"]).unwrap_or_else(|| ".git".into()));
        let repo = git_line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .and_then(|d| {
                std::path::Path::new(&d)
                    .parent()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "-".into());
        RowLog {
            via: via.into(),
            git_dir,
            target: work::check_target(std::env::var_os("CARGO_TARGET_DIR"), root),
            run: spira_config::resolve::run_dir_for_process().ok(),
            repo,
            branch: git_line(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_else(|| "-".into()),
            bead: std::env::var("SPIRA_WORK_BEAD_ID").unwrap_or_default(),
            sink: spira_otel::metrics::MetricsSink::for_component(
                spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
                    .ok()
                    .as_deref(),
                "work",
            ),
        }
    }

    /// An empty ledger for the row about to run.
    fn open_ledger(&self) {
        let _ = std::fs::create_dir_all(&self.target)
            .and_then(|()| std::fs::write(self.target.join(gate::units::LEDGER), ""));
    }

    fn record_file(&self, row: &str) -> std::path::PathBuf {
        self.git_dir
            .join(format!("{}.{row}", work::CHECKS_RECORD_FILE))
    }

    fn row(
        &self,
        row: &habits::config::Check,
        rc: Option<i32>,
        ran_s: u64,
        record_file: &std::path::Path,
    ) {
        let record: Option<gate::unitrecord::UnitRecord> = std::fs::read_to_string(record_file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let staged = row.deferred_to.is_some();
        let load1 = work::load1_now();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ts = tsd::iso_utc(now);
        let ledger = self.target.join(gate::units::LEDGER);
        let units = std::fs::read_to_string(&ledger)
            .ok()
            .filter(|t| !t.is_empty())
            .map(|t| gate::units::units(&t));
        let _ = std::fs::remove_file(ledger);
        let line = work::checks_log_line(&work::CheckLine {
            ts: &ts,
            repo: &self.repo,
            branch: &self.branch,
            bead: &self.bead,
            row: &row.name,
            via: &self.via,
            rc,
            staged,
            ran_s,
            budget_s: row.budget_ms.div_ceil(1000),
            load1,
            record: record.as_ref(),
            units: units.as_ref(),
            deferred_to: row.deferred_to.as_deref(),
        });
        if let Some(run) = &self.run {
            use std::io::Write;
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(run.join(work::CHECKS_LOG))
                .and_then(|mut f| writeln!(f, "{line}"));
        }
        self.push(row, rc, staged, ran_s, record.as_ref());
    }

    fn push(
        &self,
        row: &habits::config::Check,
        rc: Option<i32>,
        staged: bool,
        ran_s: u64,
        record: Option<&gate::unitrecord::UnitRecord>,
    ) {
        use spira_otel::metrics::Point;
        let verdict = work::check_outcome(rc, staged);
        let labels = [("repo", self.repo.as_str()), ("check", row.name.as_str())];
        let mut points = vec![Point::Seconds {
            name: "check_seconds",
            value: ran_s as f64,
        }];
        if let Some(b) = record.and_then(|r| r.build_s) {
            points.push(Point::Seconds {
                name: "check_build_seconds",
                value: b,
            });
        }
        if let Some(t) = record.and_then(|r| r.test_s) {
            points.push(Point::Seconds {
                name: "check_test_seconds",
                value: t,
            });
        }
        self.sink.push(&points, &labels);
        self.sink.push(
            &[Point::Count {
                name: "check_verdict",
                value: 1,
            }],
            &[labels[0], labels[1], ("verdict", verdict)],
        );
        if row.name == "unit-tests" && verdict == "red" && self.via == "submit" {
            self.sink.push(
                &[Point::Count {
                    name: "unit_red_at_submit",
                    value: 1,
                }],
                &[labels[0], ("bead", self.bead.as_str())],
            );
        }
    }
}

/// What `{affected}` expands to for this worktree's diff against `base`. A diff or a workspace
/// that cannot be read checks the whole workspace: the safe direction.
fn affected_scope(base: &str) -> work::Affected {
    let meta = cargo_metadata("checks").map_err(|why| println!("{why}"));
    let (Some(diff), Ok(meta)) = (diff_against(base), meta) else {
        println!("work checks: cannot read the diff against {base} or the cargo workspace; checking the whole workspace");
        return work::Affected::Workspace(Vec::new());
    };
    work::affected_scope(&diff, &meta).unwrap_or_else(|e| {
        println!(
            "work checks: cannot select the affected crates ({e}); checking the whole workspace"
        );
        work::Affected::Workspace(Vec::new())
    })
}

/// The crates `work crates` selects for this worktree's diff against `base`; empty when the diff
/// or the workspace cannot be read.
fn selected_crates(base: &str) -> Vec<String> {
    let meta = cargo_metadata("checks").map_err(|why| eprintln!("{why}"));
    let (Some(diff), Ok(meta)) = (diff_against(base), meta) else {
        return Vec::new();
    };
    work::crates_selection(&diff, &meta).unwrap_or_default()
}

fn git_line(args: &[&str]) -> Option<String> {
    let o = spira_config::bounded::bounded("git")
        .args(args)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The tip, the base and the checks file a pass is recorded against, the per-worktree file it
/// is recorded in, and whether the tree is the tip (no tracked change).
fn checks_pass_state() -> Option<(String, std::path::PathBuf, bool)> {
    let root = git_line(&["rev-parse", "--show-toplevel"])?;
    let toml = std::fs::read_to_string(std::path::Path::new(&root).join(".spira/checks.toml"))
        .unwrap_or_default();
    let file = std::path::Path::new(&root).join(git_line(&[
        "rev-parse",
        "--git-path",
        work::CHECKS_PASS_FILE,
    ])?);
    let clean =
        git_line(&["status", "--porcelain", "--untracked-files=no"]).is_some_and(|s| s.is_empty());
    Some((
        work::checks_pass_key_from(&|a| git_line(a), &toml)?,
        file,
        clean,
    ))
}

fn record_checks_pass() {
    if let Some((key, file, true)) = checks_pass_state() {
        let _ = std::fs::write(file, format!("{key}\n"));
    }
}

/// `work submit` after a passing `work checks` at the same tip runs them once, not twice.
fn checks_passed_at_tip() -> bool {
    let Some((key, file, clean)) = checks_pass_state() else {
        return false;
    };
    let recorded = std::fs::read_to_string(&file).ok();
    let passed = work::checks_already_passed(recorded.as_deref(), &key, clean);
    if passed {
        println!("work submit: the repository's checks already passed at this tip (`work checks`); not run again");
    }
    passed
}

/// Build `package` from the worktree and return its binary. Inherits `RUSTC_WRAPPER`, the
/// `SPIRA_ADMIT_*` and `SCCACHE_*` vars, so the build is admitted and warm.
fn build_from_worktree(
    root: &std::path::Path,
    package: &str,
    dirs: &[std::path::PathBuf],
    shell: Option<&repo_contract::shell::ShellEnv>,
    budget_ms: u64,
) -> Result<std::path::PathBuf, String> {
    let target = work::check_target(std::env::var_os("CARGO_TARGET_DIR"), root);
    let secs = budget_ms.div_ceil(1000).max(900).to_string();
    let path = target.join("debug").join(package);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot remove the stale {}: {e}", path.display())),
    }
    let built = spira_config::bounded::bounded_for("cargo", &secs)
        .args(["build", "-p", package, "--bin", package])
        .arg("--message-format=json-render-diagnostics")
        .args(spira_config::build::one_shot("dev"))
        .envs(shell.into_iter().flat_map(|s| s.row_vars()))
        .env("PATH", work::trusted::join_path(dirs))
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    gate::units::record(&target, &String::from_utf8_lossy(&built.stdout));
    if !built.status.success() {
        let err = String::from_utf8_lossy(&built.stderr);
        return Err(format!(
            "`cargo build -p {package}` failed ({}): {}",
            built.status,
            err.trim()
        ));
    }
    work::trusted::resolve(&path.to_string_lossy(), &[])
        .ok_or_else(|| format!("{} is not an executable after the build", path.display()))
}

/// The worktree's flake dev shell environment, or `None` when it has no `flake.nix`.
fn flake_shell(root: &std::path::Path) -> Result<Option<repo_contract::shell::ShellEnv>, String> {
    if !std::fs::read(root.join("flake.nix"))
        .is_ok_and(|f| repo_contract::shell::declares_dev_shell(&f))
    {
        return Ok(None);
    }
    use repo_contract::shell::DevShell;
    match repo_contract::shell::shell_env(
        root,
        &repo_contract::shell::nix_bin()?,
        &repo_contract::shell::cache_dir()?,
    )? {
        DevShell::Entered(env) => Ok(Some(env)),
        DevShell::Undeclared => Ok(None),
        DevShell::DoesNotEnter(e) => Err(e),
    }
}

/// Programs `work review` and `work checks` will exec that resolve nowhere, named so a missing
/// one is seen on turn one. A row that declares `build` is built by `work checks`, so it is not one.
fn unresolved_programs() -> Vec<String> {
    let dirs = work::trusted::process_dirs(true);
    let mut out = Vec::new();
    match spira_config::process::cfg("SPIRA_AGENT") {
        Ok(a) if !a.is_empty() && work::trusted::resolve(&a, &dirs).is_none() => out.push(format!(
            "the reviewer {a:?} (SPIRA_AGENT) does not resolve; `work review` cannot launch it"
        )),
        _ => {}
    }
    let root = spira_config::bounded::bounded("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    if let Some(root) = root.as_deref().map(std::path::Path::new) {
        let shell = flake_shell(root);
        let row_dirs = match &shell {
            Ok(s) => work::row_dirs(s.as_ref(), work::trusted::process_dirs(false)),
            Err(e) => {
                out.push(format!(
                    "`work checks` cannot enter the repository's dev shell: {e}"
                ));
                Vec::new()
            }
        };
        for row in work::declared_rows(root)
            .unwrap_or_default()
            .into_iter()
            .filter(|r| r.build.is_none())
        {
            let argv = work::done_argv(&row.run);
            let Ok(entered) = &shell else {
                break;
            };
            if let Some(prog) = argv
                .first()
                .filter(|p| work::row_program(root, p, entered.as_ref(), &row_dirs).is_err())
            {
                let within = if matches!(shell, Ok(Some(_))) {
                    " in the repository's flake dev shell"
                } else {
                    ""
                };
                out.push(format!("check {:?} runs {prog:?}, which resolves nowhere{within}; `work checks` will fail it", row.name));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `f` with this thread's config read from a fixture declaring `declare`.
    fn configured<T>(dir: &testkit::TempDir, declare: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
        let toml = spira_config::process::fixture_toml(dir.path(), declare);
        let _env = testkit::env(&[(spira_config::process::TOML_ENV, toml.to_str())]);
        spira_config::process::with_fresh(f).expect("the fixture resolves")
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    #[test_id(t8iwu51)]
    #[test]
    fn an_absent_store_socket_is_not_running_after_the_wait_and_nothing_was_sent() {
        let dir = testkit::TempDir::new("work-not-running");
        let e = configured(&dir, &[("SPIRA_LC_RETRY_BUDGET_MS", "200")], || {
            send_to(
                &dir.join("sock"),
                &argv(&["work", "sp-a", "show"]),
                REPLY_WAIT,
            )
        })
        .unwrap_err();
        assert!(matches!(e, Unsent::NotRunning { .. }), "{e:?}");
        let said = e.to_string();
        assert!(
            said.contains("work:")
                && said.contains("attempt(s) over")
                && said.contains("retry budget spent"),
            "what was tried: {said}"
        );
    }

    #[test_id(txuapu4)]
    #[test]
    fn a_verb_the_store_cut_at_its_deadline_is_sent_again_under_one_id() {
        use std::io::{BufRead, Write};
        let dir = testkit::TempDir::new("work-cut");
        let listener = std::os::unix::net::UnixListener::bind(dir.join("sock")).unwrap();
        let server = std::thread::spawn(move || {
            let answers = [(2, spira_store::lc_call::DEADLINE_ANSWER), (0, "noted")];
            answers.map(|(code, body)| {
                let (stream, _) = listener.accept().unwrap();
                let mut head = String::new();
                std::io::BufReader::new(&stream)
                    .read_line(&mut head)
                    .unwrap();
                write!(
                    &stream,
                    "{{\"exit_code\":{code},\"len\":{}}}\n{body}",
                    body.len()
                )
                .unwrap();
                serde_json::from_str::<serde_json::Value>(&head).unwrap()["request_id"]
                    .as_str()
                    .map(str::to_string)
            })
        });
        let got = configured(&dir, &[], || {
            send_to(
                &dir.join("sock"),
                &argv(&["work", "sp-a", "note", "x"]),
                REPLY_WAIT,
            )
        })
        .unwrap();
        assert_eq!(got, (0, "noted".to_string()));
        let [first, second] = server.join().unwrap();
        assert!(first.is_some() && first == second, "{first:?} {second:?}");
    }

    #[test_id(taeb2w3)]
    #[test]
    fn a_socket_that_cannot_be_a_store_stays_a_fault_not_a_wait() {
        let dir = testkit::TempDir::new("work-not-a-store");
        std::fs::write(dir.join("a-file"), "").unwrap();
        let e = send_to(
            &dir.join("a-file").join("sock"),
            &argv(&["work", "sp-a", "show"]),
            REPLY_WAIT,
        )
        .unwrap_err();
        assert!(matches!(e, Unsent::Other(_)), "{e:?}");
    }

    #[test_id(t3czz4v)]
    #[test]
    fn the_refusal_reports_the_wait() {
        assert!(refusal(R::StoreNotRunning, "", &[("secs", "30")])
            .contains("store not running: nothing was sent; waited 30s"));
    }

    fn recorded(
        output: &str,
    ) -> impl Fn(&[String], Duration) -> Result<(i32, String), Unsent> + 'static {
        let record = format!(r#"{{"state":"done","code":0,"output":{output:?}}}"#);
        move |req, _| {
            if req.iter().any(|a| a == "show") {
                assert_eq!(req.last().unwrap(), "wr-7");
                Ok((0, record.clone()))
            } else {
                Ok((0, "queued wr-7".into()))
            }
        }
    }

    #[test_id(tjgjdqb)]
    #[test]
    fn a_reply_that_is_not_a_receipt_is_returned_without_polling() {
        let calls = std::cell::Cell::new(0);
        let send = |_: &[String], _: Duration| {
            calls.set(calls.get() + 1);
            Ok((2, "queued wr-7".to_string()))
        };
        assert_eq!(
            answered(&send, &["x".into()], Duration::from_secs(1)).unwrap(),
            (2, "queued wr-7".to_string())
        );
        let plain = |_: &[String], _: Duration| {
            calls.set(calls.get() + 1);
            Ok((0, "hello".to_string()))
        };
        assert_eq!(
            answered(&plain, &["x".into()], Duration::from_secs(1)).unwrap(),
            (0, "hello".to_string())
        );
        assert_eq!(calls.get(), 2);
    }

    #[test_id(txq65iv)]
    #[test]
    fn a_recorded_verb_prints_the_answer_of_its_record() {
        let send = recorded("done it");
        assert_eq!(
            answered(&send, &["x".into()], Duration::from_secs(1)).unwrap(),
            (0, "done it".to_string())
        );
    }
}
