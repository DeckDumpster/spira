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

use spira_config::contained;
use spira_provider_sdk::env_names;
use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::time::Duration;
use work::help::{refusal, R};

const CANNOT_TELL: i32 = work::CANNOT_TELL;
const REFUSED: i32 = work::REFUSED;
// batch-job: a reply under batch load can lag seconds.
const REPLY_WAIT: Duration = Duration::from_secs(30);
// batch-job: a lane verb's broker-run tool is bounded at 300 s by the broker; wait just past it.
const TOOL_TIMEOUT: Duration = Duration::from_secs(310);
// batch-job: a boxed session's checks run while its request is held; each row and the contract
// check carry their own bound on the host.
const RELAYED_CHECKS_WAIT: Duration = Duration::from_secs(4 * 3600);
/// Heads the last line of a host run's output: the branch's tip and the tests it waived.
const CONFINED_TRAILER: &str = "spira-confined: ";

fn main() {
    if spira_config::verbs::answered(work::verbs()) {
        return;
    }
    spira_otel::metrics::process::begin_with("work", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(verb) = args.first().cloned() else {
        eprintln!(
            "usage: work <verb> [args...] (verbs: {}, {})",
            work::VERBS.join(", "),
            spira_config::verbs::names(work::LOCAL_VERBS)
                .collect::<Vec<_>>()
                .join(", ")
        );
        {
            let code = CANNOT_TELL;
            spira_otel::metrics::process::finish(code);
            std::process::exit(code)
        };
    };
    let verb_args = args[1..].to_vec();
    if let Some(dir) = std::env::var_os(system_paths::boxed::MAIL_ENV) {
        work::mail::print(std::path::Path::new(&dir), &mut std::io::stdout());
    }
    spira_otel::metrics::process::operation(if work::verbs().any(|v| v == verb) {
        &verb
    } else {
        "unknown"
    });
    if let Some(t) = work::help::help_requested(&verb, &verb_args) {
        print!("{t}");
        {
            spira_otel::metrics::process::finish(0);
            std::process::exit(0)
        };
    }
    if let Some(local) = spira_config::verbs::find(work::LOCAL_VERBS, &verb) {
        let code = match local {
            work::Local::Prime => prime(),
            work::Local::Help => help(&verb_args),
            work::Local::StatuteCheck => statute_check(&verb_args),
            work::Local::Review => review(&verb_args),
            work::Local::Law => law(&verb_args),
            work::Local::Checks => checks(&verb_args, "checks"),
            work::Local::Test => test(&verb_args),
            work::Local::Crates => crates(&verb_args),
        };
        spira_otel::metrics::process::finish(code);
        std::process::exit(code)
    }

    // A lane verb (sp-st0mm) runs unbound too — a lane persona has no bead of its own — and
    // sends `-` in the bound slot; a bound verb refuses without a binding.
    let bound = match std::env::var("SPIRA_WORK_BEAD_ID") {
        Ok(b) if !b.is_empty() => b,
        _ if !work::needs_binding(&verb, &verb_args) => "-".to_string(),
        _ => {
            eprintln!("{}", refusal(R::NoBinding, "", &[]));
            {
                let code = CANNOT_TELL;
                spira_otel::metrics::process::finish(code);
                std::process::exit(code)
            };
        }
    };
    if verb == "submit" && verb_args.first().is_some_and(|a| a == "--fences-only") {
        let code = match boxed_fences(&bound, &verb_args[1..]) {
            Ok(()) => 0,
            Err(refused) => {
                eprintln!("{refused}");
                REFUSED
            }
        };
        spira_otel::metrics::process::finish(code);
        std::process::exit(code)
    }
    let actor = spira_store::lc_call::session_actor();
    // A lane verb never consults the prefix, so it never reads it and never fails on it.
    let prefix = if work::needs_binding(&verb, &verb_args) {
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
    // A boxed session's checks and contract check run on the host, in testenv's confined runner,
    // and its fences there too before the request is relayed: nothing the box wrote runs as the
    // host user.
    let boxed = in_a_box();
    // However a boxed submit was refused, the session may need what has landed to answer it.
    let end = |code: i32| -> ! {
        if verb == "submit" && boxed && code != 0 {
            take_up_landing_ref(&bound);
        }
        spira_otel::metrics::process::finish(code);
        std::process::exit(code)
    };
    if verb == "submit" && (boxed || !checks_passed_at_tip()) && {
        let (code, waived) = if boxed {
            relayed_checks(&bound, work::unit_red_on_base(&prefix, &verb_args))
        } else {
            run_checks(&[], base_red, "submit", None)
        };
        red_tests = waived;
        code != 0
    } {
        eprintln!("work submit: refused: the repository's done checks failed (output above) — fix them, commit, and run `work submit` again; `work checks` runs them alone");
        end(REFUSED);
    }
    if verb == "submit" && !boxed {
        let refused = submit_fences()
            .err()
            .or_else(|| contract_gate(None).err().map(contract_refusal));
        if let Some(refused) = refused {
            eprintln!("{refused}");
            spira_otel::metrics::process::finish(REFUSED);
            std::process::exit(REFUSED)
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
    let collected = work::gather_body(
        &verb,
        &verb_args,
        |p| std::fs::read_to_string(p).map_err(|e| e.to_string()),
        read_stdin,
    );
    let (verb_args, body) = match collected {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            end(REFUSED);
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
            end(REFUSED);
        }
    };

    // A harness tool (a queue step) reads the whole graph, and a filing verb
    // runs bead.sh; the broker bounds both at 300 s, so this client waits that long and no longer.
    let runs_tool = work::LANE_VERBS.contains(&verb.as_str())
        || matches!(
            verb.as_str(),
            "file-followup" | "split" | "submit" | "ack" | "sheet" | "issue"
        );
    let wait = match runs_tool {
        // The door judges a boxed submit, confined, before it relays it.
        true if verb == "submit" && boxed => RELAYED_CHECKS_WAIT,
        true => TOOL_TIMEOUT,
        false => REPLY_WAIT,
    };
    if verb == "submit" && boxed {
        eprintln!("work submit: waiting for the host to judge the commit and record the submit");
    }
    let answer = answered(&send, &req, wait);
    match answer {
        Ok((code, out)) => {
            spira_store::lc_call::print_answer(code, &out);
            end(code);
        }
        Err(e) => end(report_unsent(e)),
    }
}

fn prime() -> i32 {
    print!(
        "{}",
        work::help::prime(
            &session_persona(),
            std::path::Path::new("spira/runes").is_dir(),
        )
    );
    if in_a_box() {
        print!("{}", work::help::BOX_CRATES);
    }
    for w in unresolved_programs() {
        println!("\nwork prime: warning: {w}");
    }
    0
}

fn help(verb_args: &[String]) -> i32 {
    match verb_args {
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
            return Err(Unsent::GaveUp(record_timeout(id, &out)));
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
    GaveUp(String),
}

impl std::fmt::Display for Unsent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unsent::NotRunning { why, .. } => f.write_str(why),
            Unsent::Other(e) | Unsent::GaveUp(e) => f.write_str(e),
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
        Unsent::GaveUp(text) => {
            eprintln!("{text}");
            return REFUSED;
        }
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
    let actor = spira_store::lc_call::session_actor();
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
    if let [first, rest @ ..] = args {
        if first == "--add" {
            return add_crate(rest);
        }
    }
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

/// The door's `test` carries a box's crate requests to the host behind these.
const CRATE_FLAG: &str = "--crate";
const LOCKED_FLAG: &str = "--locked-crates";

/// `work crates --add`: in a box, asks the host to supply a crate this machine lacks.
fn add_crate(args: &[String]) -> i32 {
    if !in_a_box() {
        eprintln!("work crates: refused: this session has the network; use `cargo add`");
        return REFUSED;
    }
    let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
    let mut req = ["work", &bead, "test", CRATE_FLAG]
        .map(String::from)
        .to_vec();
    req.extend(args.iter().cloned());
    eprintln!("work: waiting for the host to fetch the crate");
    match ask_host(&req) {
        Ok(reply) => {
            print!("{}", reply.out);
            eprint!("{}", reply.err);
            reply.code
        }
        Err(e) => {
            eprintln!("work crates: {e}");
            CANNOT_TELL
        }
    }
}

fn host_toolbox() -> Result<spira_config::toolbox::Toolbox, String> {
    work::confined::toolbox()?.ok_or_else(|| "only a box's host supplies crates".to_string())
}

fn host_crate(args: &[String]) -> i32 {
    let supplied = work::supply::parse(args).and_then(|w| {
        host_toolbox()
            .and_then(|tools| work::supply::fetch(&tools, std::slice::from_ref(&w)))
            .map(|()| w.clone())
            .map_err(|why| work::supply::refused(&w.to_string(), &why))
    });
    match supplied {
        Ok(w) => {
            println!("work crates: {w} and what it needs are in the crate cache; add it with `cargo add` or in Cargo.toml, and build");
            if checks_run_in_an_image() {
                println!("work crates: this repository's checks run in its own image, which holds its own crates; if they cannot find this one, say so with `work blocked`");
            }
            0
        }
        Err(why) => {
            eprintln!("work crates: refused: {why}");
            REFUSED
        }
    }
}

/// Whether the rows run in an image of the repository's own, where the host's cache is not.
fn checks_run_in_an_image() -> bool {
    let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
    confined_session(&bead)
        .ok()
        .and_then(|s| s.registered().map(String::from))
        .and_then(|repo| spira_config::check_policy::read(&repo).ok().flatten())
        .is_some_and(|p| {
            p.isolation == Some(spira_config::check_policy::Isolation::Offline)
                && !p.check.is_empty()
        })
}

/// The landing ref's commit for a registered repository's checkout; `None` otherwise, so an
/// unregistered tree never treats its own `HEAD` as the landing ref.
fn landed_commit(tree: &std::path::Path) -> Option<String> {
    let at = |args: &[&str]| testenv::confined::git(tree, &[], args).ok();
    let common = at(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
    let checkout = std::path::Path::new(&common).parent()?;
    let reg =
        spira_config::repos::Registry::from_env_checkout(std::env::vars().collect(), checkout);
    let shown = checkout.to_string_lossy();
    let registered = reg.map_present()
        && (reg.name_at(&shown).is_some()
            || reg
                .name_of_checkout(&shown)
                .is_some_and(|n| reg.names().iter().any(|r| r == &n)));
    if !registered {
        return None;
    }
    let landref = spira_config::repos::landref(&reg, &shown)?;
    let qualified = spira_config::repos::qualify_base_ref(&landref, &shown);
    at(&[
        "rev-parse",
        "--verify",
        "-q",
        &format!("{qualified}^{{commit}}"),
    ])
}

/// The crates of the tree's lock files, supplied before its box starts.
fn host_locked() -> i32 {
    let supplied = host_toolbox().and_then(|tools| {
        let root =
            git_line(&["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
        let root = std::path::Path::new(&root);
        let landed = landed_commit(root);
        work::supply::locked(&tools, root, landed.as_deref())
    });
    match supplied {
        Ok(()) => 0,
        Err(why) => {
            println!(
                "work crates: not every crate of this branch's Cargo.lock could be supplied.\n{why}"
            );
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

/// Cargo resolves a toolchain and takes the build lock before it answers, so the generic call
/// bound cuts it on a loaded host.
const CARGO_METADATA_SECS: &str = "60";

/// The workspace as cargo reports it, or `verb`'s refusal saying why cargo did not.
fn cargo_metadata(verb: &str) -> Result<String, String> {
    use spira_config::bounded::{bounded_for, EXIT_DEADLINE};
    let o = bounded_for("cargo", CARGO_METADATA_SECS)
        .args(["metadata", "--format-version", "1", "--no-deps"])
        .output()
        .map_err(|e| refusal(R::CargoNotRun, verb, &[("err", &e.to_string())]))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    let status = o.status.code().unwrap_or(-1);
    let why = match status {
        EXIT_DEADLINE => refusal(R::CargoCut, verb, &[("secs", CARGO_METADATA_SECS)]),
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

fn check_target_dir(root: &std::path::Path) -> std::path::PathBuf {
    work::check_target(std::env::var_os("CARGO_TARGET_DIR"), root)
}

const TEST_RUNNER: &str = "tools/test-sandbox/runner";

// batch-job: testenv bounds its own queueing, compiles and tiers.
const SUITE_SECS: &str = "0";

/// `work test` where the worktree has no test sandbox: testenv's run of the repository's suite on
/// the last commit, which the host makes for a box.
fn suite_test(args: &[String]) -> i32 {
    if !args.is_empty() {
        return refuse_narrowing(args);
    }
    let dirty = match git_output(&["status", "--porcelain", "-z", "--no-renames"]) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("work test: cannot tell what is uncommitted: {e}");
            return CANNOT_TELL;
        }
    };
    let dirty: Vec<&str> = dirty.split('\0').filter_map(|e| e.get(3..)).collect();
    if !dirty.is_empty() {
        println!(
            "work test: testenv tests the last commit; NOT tested, uncommitted: {}",
            dirty.join(", ")
        );
    }
    if !in_a_box() {
        return suite_run(false);
    }
    let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
    let req = ["work", &bead, "test"].map(String::from);
    eprintln!("work: waiting for the host to run the repository's tests");
    match ask_host(&req) {
        Ok(reply) => {
            print!("{}", reply.out);
            eprint!("{}", reply.err);
            take_up_landing_ref(&bead);
            reply.code
        }
        Err(e) => {
            eprintln!("work test: {e}");
            CANNOT_TELL
        }
    }
}

fn refuse_narrowing(args: &[String]) -> i32 {
    let words = args.join(" ");
    eprintln!("{}", refusal(R::TestNarrow, "test", &[("words", &words)]));
    REFUSED
}

/// testenv on the branch's commit; `confined` is the host's run for a box, started outside the
/// box's tree so that testenv never builds in it.
fn suite_run(confined: bool) -> i32 {
    let refuse = |err: &str| {
        eprintln!("{}", refusal(R::TestSuite, "test", &[("err", err)]));
        REFUSED
    };
    let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
    let session = match confined_session(&bead) {
        Ok(s) => s,
        Err(e) => return refuse(&e),
    };
    let dirs = work::trusted::process_dirs(false);
    let Some(testenv) = work::trusted::resolve("testenv", &dirs) else {
        return refuse("there is no testenv on PATH or in the release");
    };
    let checkout = session.source.repo.to_string_lossy().into_owned();
    let repo = session.registered().unwrap_or(&checkout);
    let mut command = spira_config::bounded::bounded_for(&testenv, SUITE_SECS);
    command
        .args([session.source.commit.as_str(), repo])
        .stdout(std::process::Stdio::piped());
    if confined {
        command.current_dir(&session.common);
    }
    // testenv does not say where its compiles end, and it bounds the whole run itself.
    let _mark = mark_session();
    let ran = command.spawn().and_then(|mut child| {
        let mut verdict = String::new();
        if let Some(out) = child.stdout.take() {
            std::io::BufRead::split(std::io::BufReader::new(out), b'\n')
                .map_while(Result::ok)
                .for_each(|line| {
                    let line = String::from_utf8_lossy(&line);
                    println!("{line}");
                    if line.starts_with("VERDICT ") {
                        verdict = line.into_owned();
                    }
                });
        }
        Ok((child.wait()?, verdict))
    });
    let (status, verdict) = match ran {
        Ok(r) => r,
        Err(e) => return refuse(&e.to_string()),
    };
    if verdict
        .split_whitespace()
        .any(|w| w == "reason=no-test-entry")
    {
        println!("work test: this repository declares no test suite — nothing was tested, and that is not a pass");
    }
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    if code == 0 && !verdict.starts_with("VERDICT GREEN ") {
        eprintln!("work test: testenv exited 0 without a green verdict");
        return CANNOT_TELL;
    }
    code
}

/// `work test [cargo test args]`: `work::test_plan`'s commands, each under the worktree's test
/// sandbox. The first that fails ends the run with its code. Without a sandbox, [`suite_test`].
fn test(args: &[String]) -> i32 {
    use std::sync::mpsc::RecvTimeoutError;
    let refuse = |id: R, vars: &[(&str, &str)]| {
        eprintln!("{}", refusal(id, "test", vars));
        REFUSED
    };
    // The door puts a box's own words after this flag: none of them may reach cargo on the host.
    if let [first, rest @ ..] = args {
        if first == "--confined" {
            return match rest {
                [] => suite_run(true),
                [flag, spec @ ..] if flag == CRATE_FLAG => host_crate(spec),
                [flag] if flag == LOCKED_FLAG => host_locked(),
                _ => refuse_narrowing(rest),
            };
        }
    }
    let Some(root) = git_line(&["rev-parse", "--show-toplevel"]) else {
        return refuse(R::TestWorktree, &[]);
    };
    if !std::path::Path::new(&root).join(TEST_RUNNER).is_file() {
        return suite_test(args);
    }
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
    let config = check_target_dir(root).join("work-test-nextest.toml");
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
    let runner = root.join(TEST_RUNNER);
    let mut check = check_of(args, &members).and_then(|c| RowCompile::begin(Some(&c)));
    let per_command_row = check.is_none();
    let wrapper = members.iter().any(|m| m.test_wrapper).then(|| {
        check_target_dir(root)
            .join("debug")
            .join(spira_config::unit_tier::WRAPPER_BIN)
    });
    let ran = work::run_plan(&plan, |command| {
        if let Some(wrapper) = wrapper
            .as_ref()
            .filter(|_| work::compile_step(command) == "test compile")
        {
            let probe = work::wrapper_probe(&deadlines.config(true)).unwrap_or_default();
            let secs = (deadlines.unit.0 * deadlines.unit.1).to_string();
            // batch-job: a probe of `true`, bounded by the unit deadline.
            let takes = match spira_config::bounded::bounded_for(wrapper, &secs)
                .args(&probe)
                .output()
            {
                Ok(o) => o.status.success(),
                Err(e) => {
                    eprintln!(
                        "work test: cannot probe the test wrapper {}: {e}",
                        wrapper.display()
                    );
                    true
                }
            };
            if !takes {
                eprintln!(
                    "{}",
                    refusal(
                        R::TestWrapper,
                        "test",
                        &[
                            ("words", &probe[..probe.len() - 1].join(" ")),
                            ("base", work::CHECKS_BASE)
                        ],
                    )
                );
                return Ok(REFUSED);
            }
        }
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

/// The landing ref of the repository this worktree belongs to: the box's, told by its host, else
/// the registry's.
fn own_landing_ref() -> String {
    let told = std::env::var(system_paths::boxed::LANDREF_ENV).ok();
    told.filter(|r| !r.is_empty())
        .or_else(|| {
            let common = git_line(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
            let checkout = std::path::Path::new(&common).parent()?.to_path_buf();
            let reg = spira_config::repos::Registry::from_env_checkout(
                std::env::vars().collect(),
                &checkout,
            );
            spira_config::repos::landref(&reg, &checkout.to_string_lossy())
        })
        .unwrap_or_else(|| "local/main".to_string())
}

/// `work review`: the bound bead's text and the branch diff, read by one reviewer session.
fn review(args: &[String]) -> i32 {
    if in_a_box() {
        return relayed_review(args);
    }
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
    let actor = spira_store::lc_call::session_actor();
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
    let base = opts.base.clone().unwrap_or_else(own_landing_ref);
    let diff = match spira_config::bounded::bounded("git")
        .args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--end-of-options",
            &format!("{base}...HEAD"),
        ])
        .output()
    {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => {
            eprintln!("{}", refusal(R::ReviewGit, "review", &[("base", &base)]));
            return REFUSED;
        }
    };
    let input = work::review::input(&item, &diff);
    if opts.input {
        print!("{input}");
        return 0;
    }
    let cfg = |k: &str| spira_config::process::cfg(k);
    let persona = session_persona();
    let spec = spira_config::process::spec();
    let model = spec
        .clone()
        .and_then(|t| work::review::persona_model(&persona, &t));
    let agent = match &spec {
        Ok(t) => work::review::reviewer_agent(
            &persona,
            t,
            cfg("SPIRA_AGENT"),
            &work::trusted::process_dirs(true),
        ),
        Err(e) => Err(work::review::AgentErr::Config(e.clone())),
    };
    let (agent, model) = match (agent, model) {
        (Ok(a), Ok(m)) => (a, m),
        (Err(work::review::AgentErr::Unset), _) => {
            eprintln!("{}", refusal(R::ReviewAgentUnset, "review", &[]));
            return REFUSED;
        }
        (Err(work::review::AgentErr::Config(e)), _) | (_, Err(e)) => {
            eprintln!("{}", refusal(R::ReviewConfig, "review", &[("err", &e)]));
            return REFUSED;
        }
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    let secs = opts.timeout.as_secs();
    match work::review::run(
        &agent,
        &work::review::agent_argv(&model),
        &input,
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

/// The fences that only read git: session scratch, the product brief, and what the release reads.
fn submit_fences() -> Result<(), String> {
    scratch_gate().map_err(|e| refusal(R::SubmitScratch, "submit", &[("err", &e)]))?;
    brief_gate().map_err(|e| refusal(R::SubmitBrief, "submit", &[("err", &e)]))?;
    std::env::current_dir()
        .map_err(|e| e.to_string())
        .and_then(|cwd| work::reads::reads_gate(&cwd, &std::env::vars().collect()))
        .map_err(|e| refusal(R::SubmitReads, "submit", &[("err", &e)]))
}

fn contract_refusal(e: String) -> String {
    if e.starts_with("not met ") {
        format!("work submit: refused: the branch changes the repository's landing contract and leaves it unmet:\n{e}\nfix the contract files, commit, and run `work submit` again; `repo-contract check <repo> --tree .` shows every clause")
    } else {
        format!("work submit: refused: the branch changes the repository's landing contract and it cannot be judged: {e}")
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

/// Refuses a submit to a non-home repository whose diff against its landing ref edits a contract
/// file and leaves the environment or deploy clause not met on this worktree.
fn contract_gate(confined: Option<&mut work::confined::Session>) -> Result<(), String> {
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
    if let Some(session) = confined {
        let (code, out) = session.contract(&exe)?;
        return match work::contract::refusal(Some(code), &out) {
            Some(e) => Err(e),
            None if code == 0 => Ok(()),
            // Unjudged here is never relayed: the box has no one else to judge it.
            None => Err(format!("repo-contract could not tell: {}", out.trim())),
        };
    }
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

fn in_a_box() -> bool {
    std::path::Path::new(system_paths::boxed::MARKER).exists()
}

fn confined_session(bead: &str) -> Result<work::confined::Session, String> {
    let root = git_line(&["rev-parse", "--show-toplevel"]).ok_or("not inside a git worktree")?;
    work::confined::Session::open(std::path::Path::new(&root), bead)
}

/// The host's side of a boxed submit, before it is relayed: the fences, the declared checks
/// unless this commit already passed them here, and the contract check.
fn boxed_fences(bead: &str, submit_args: &[String]) -> Result<(), String> {
    submit_fences()?;
    let cannot = |why: String| format!("work submit: refused: {why}");
    let mut session = confined_session(bead).map_err(cannot)?;
    let rows = session
        .rows()
        .map_err(|e| cannot(format!("its checks cannot be read ({e})")))?;
    let value = |flag: &str| {
        let at = submit_args.iter().position(|a| a == flag)?;
        submit_args.get(at + 1).map(String::as_str)
    };
    if !rows.is_empty() {
        let waived = match session.judged() {
            Some(waived) => waived,
            None => {
                let tip = session.source.commit.clone();
                let base_red = value(work::UNIT_RED_ON_BASE).is_some();
                let (code, waived) = run_checks(
                    &[],
                    base_red,
                    "submit",
                    Some(&mut HostRun {
                        session: &mut session,
                        uncommitted: Vec::new(),
                    }),
                );
                if code != 0 {
                    return Err(cannot(
                        "the repository's done checks failed (output above) — fix them, commit, and run `work submit` again; `work checks` runs them alone".into(),
                    ));
                }
                if session.source.commit != tip {
                    return Err(cannot(
                        "the checks committed fixes to the branch; run `work submit` again".into(),
                    ));
                }
                waived.join(",")
            }
        };
        if value(work::UNIT_RED_TESTS).is_some_and(|claimed| claimed != waived) {
            return Err(cannot(
                "it names failing tests the checks did not waive; run `work submit` again".into(),
            ));
        }
    }
    contract_gate(Some(&mut session)).map_err(contract_refusal)
}

/// Brings this box's landing ref up to the host's, and says what came of it.
fn take_up_landing_ref(bead: &str) {
    use spira_store::session_door::{Landing, LANDING_ASK};
    let req = ["work", bead, "checks", LANDING_ASK].map(String::from);
    let host = ask_host(&req).and_then(|answer| match answer.code {
        0 => serde_json::from_str::<Landing>(&answer.out).map_err(|e| e.to_string()),
        _ => Err(answer.text()),
    });
    let told = match host {
        Ok(host) => work::landing::bring_up(&host, &git_output),
        Err(why) => Some(format!(
            "this box's copy of the landing ref may be old: {why}"
        )),
    };
    if let Some(told) = told {
        eprintln!("work: {told}");
    }
}

/// `work review` in a box: the host runs the box's own tool over the diff, in a box of its own.
fn relayed_review(args: &[String]) -> i32 {
    let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
    let mut req = ["work", &bead, "review"].map(String::from).to_vec();
    req.extend(args.iter().cloned());
    match ask_host(&req) {
        Ok(reply) => {
            print!("{}", reply.out);
            eprint!("{}", reply.err);
            reply.code
        }
        Err(e) => {
            eprintln!("work review: {e}");
            CANNOT_TELL
        }
    }
}

/// One request the box's door answers itself, held open while the host does the work.
fn ask_host(req: &[String]) -> Result<spira_store::lc_call::Reply, String> {
    use spira_store::lc_call::{connect_within, exchange_once};
    spira_config::process::cfg("SPIRA_LC_SOCKET").and_then(|socket| {
        connect_within(std::path::Path::new(&socket), RELAYED_CHECKS_WAIT)
            .and_then(|s| exchange_once(s, req, None))
            .map_err(|f| f.into_text())
    })
}

/// `work checks` in a box: asks the host to run the rows on the branch's commit, prints what it
/// says, and takes up any commit the rows' fixes made.
fn relayed_checks(bead: &str, red_on_base: Option<&str>) -> (i32, Vec<String>) {
    let failed = |why: String| {
        eprintln!("work checks: {why}");
        (CANNOT_TELL, Vec::new())
    };
    let mut req = ["work", bead, "checks"].map(String::from).to_vec();
    if let Some(id) = red_on_base {
        req.extend([work::UNIT_RED_ON_BASE.to_string(), id.to_string()]);
    }
    let status = git_output(&[
        "status",
        "--porcelain",
        "-z",
        "--no-renames",
        "--untracked-files=no",
    ]);
    let dirty: Vec<String> = match status {
        Ok(s) => s
            .split('\0')
            .filter_map(|e| e.get(3..))
            .map(String::from)
            .collect(),
        Err(e) => return failed(e),
    };
    if !dirty.is_empty() {
        req.extend(["--uncommitted".to_string(), dirty.join("\n")]);
    }
    eprintln!("work: waiting for the host to run the repository's checks");
    let reply = match ask_host(&req) {
        Ok(r) => r,
        Err(e) => return failed(e),
    };
    let out = reply.out.trim_end_matches('\n');
    let (body, last) = match out.rsplit_once('\n') {
        Some((body, last)) => (body, last),
        None => ("", out),
    };
    let trailer = last
        .strip_prefix(CONFINED_TRAILER)
        .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());
    let shown = if trailer.is_some() { body } else { out };
    if !shown.is_empty() {
        println!("{shown}");
    }
    eprint!("{}", reply.err);
    let Some(trailer) = trailer else {
        return (reply.code, Vec::new());
    };
    if let Some(Err(e)) = trailer["tip"].as_str().map(take_up) {
        return failed(format!(
            "the checks committed fixes on the host that this tree could not take up: {e}"
        ));
    }
    let waived = trailer["waived"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t.as_str().map(String::from))
        .collect();
    (reply.code, waived)
}

fn git_output(args: &[&str]) -> Result<String, String> {
    let o = spira_config::bounded::bounded("git")
        .args(args)
        .output()
        .map_err(|e| format!("git {}: {e}", args[0]))?;
    if !o.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args[0],
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// Moves this tree's branch to `tip`, a commit of fixes the host made on top of it.
fn take_up(tip: &str) -> Result<(), String> {
    let head = git_output(&["rev-parse", "HEAD"])?;
    let head = head.trim();
    if head == tip {
        return Ok(());
    }
    let branch = git_output(&["symbolic-ref", "-q", "HEAD"])?;
    let changed = git_output(&["diff", "--name-only", "--no-renames", "-z", head, tip])?;
    let source = format!("--source={tip}");
    let mut restore = vec![
        "--literal-pathspecs",
        "restore",
        &source,
        "--staged",
        "--worktree",
        "--",
    ];
    restore.extend(changed.split('\0').filter(|p| !p.is_empty()));
    git_output(&restore)?;
    git_output(&["update-ref", branch.trim(), tip, head]).map(drop)
}

/// The host's run of a boxed session's rows.
struct HostRun<'a> {
    session: &'a mut work::confined::Session,
    /// The tracked paths the session's tree holds uncommitted.
    uncommitted: Vec<String>,
}

/// `work checks --confined`: what the session door runs on the host for a box's `work checks`.
fn host_checks(args: &[String]) -> i32 {
    let (mut base_red, mut uncommitted) = (false, Vec::new());
    for pair in args.chunks(2) {
        match pair {
            [flag, _] if flag == work::UNIT_RED_ON_BASE => base_red = true,
            [flag, paths] if flag == "--uncommitted" => {
                uncommitted = paths.split('\n').map(String::from).collect()
            }
            _ => {
                eprintln!("{}", refusal(R::ChecksUsage, "checks", &[]));
                return REFUSED;
            }
        }
    }
    let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
    let mut session = match confined_session(&bead) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("work checks: refused: {e}");
            return REFUSED;
        }
    };
    let (code, waived) = run_checks(
        &[],
        base_red,
        "checks",
        Some(&mut HostRun {
            session: &mut session,
            uncommitted,
        }),
    );
    println!(
        "{CONFINED_TRAILER}{}",
        serde_json::json!({"tip": session.source.commit, "waived": waived})
    );
    code
}

/// `work checks [--list]`: the repository's `[[check]]` rows from `.spira/checks.toml`, run in
/// order from the worktree root. Every row runs; the exit is non-zero if any failed.
fn checks(args: &[String], via: &str) -> i32 {
    match args {
        [confined, rest @ ..] if confined == "--confined" => host_checks(rest),
        [flag, row, sep, prog, args @ ..] if flag == "--supervise" && sep == "--" => {
            supervise(row, prog, args)
        }
        [] if in_a_box() => {
            let bead = std::env::var(env_names::WORK_BEAD_ID).unwrap_or_default();
            let code = relayed_checks(&bead, None).0;
            take_up_landing_ref(&bead);
            code
        }
        _ => run_checks(args, false, via, None).0,
    }
}

/// `work checks --supervise <row> -- <program>`: a confined row's program, run inside its box,
/// where the box's end would otherwise take what it left running without a word.
fn supervise(row: &str, prog: &str, args: &[String]) -> i32 {
    let ran = contained::adopt_orphans().and_then(|()| {
        let mut program = spira_config::bounded::bounded_for(prog, "0")
            .join_group()
            .args(args)
            .spawn()?;
        contained::wait(&mut program)
    });
    print!("{}", work::left_running(row, &contained::end_all(&[]).left));
    match ran {
        Ok(status) => status.code().unwrap_or(REFUSED),
        Err(e) => {
            eprintln!("work checks: cannot run {prog}: {e}");
            spira_config::bounded::EXIT_NOT_FOUND
        }
    }
}

/// [`checks`], with the failing test names of every red row deferred to the `gate` when
/// `base_red` waives it (a submit naming the bead that records the base red).
fn run_checks(
    args: &[String],
    base_red: bool,
    via: &str,
    mut confined: Option<&mut HostRun>,
) -> (i32, Vec<String>) {
    let list_only = match args {
        [] => false,
        [a] if a == "--list" => true,
        _ => {
            eprintln!("{}", refusal(R::ChecksUsage, "checks", &[]));
            return (REFUSED, Vec::new());
        }
    };
    // Before anything a Mac's second start of this program would repeat.
    // A confined run's checks start in their box, not here.
    if let Some(Err(e)) = confined.is_none().then(contained::adopt_orphans) {
        eprintln!("work checks: cannot keep hold of what a check starts: {e}");
        return (REFUSED, Vec::new());
    }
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
    let declared = match &confined {
        Some(host) => host.session.rows(),
        None => work::declared_rows(root),
    };
    let rows = match declared {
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
    if let Some(host) = &mut confined {
        if let Err(why) = host.session.preflight(&rows) {
            eprintln!("work checks: refused: {why}");
            return (REFUSED, Vec::new());
        }
    }
    if let Some(host) = confined.as_ref().filter(|h| !h.uncommitted.is_empty()) {
        println!(
            "work checks: the checks run on the last commit; not checked, uncommitted: {}",
            host.uncommitted.join(", ")
        );
    }
    // A dev shell is evaluated from the tree on the host; a confined row has its image instead.
    let shell = if list_only || confined.is_some() {
        Ok(None)
    } else {
        flake_shell(root)
    };
    let mut failed = Vec::new();
    // Each failed row's last line, restated after the last row.
    let mut said: Vec<String> = Vec::new();
    let mut deferred = false;
    let mut waived_tests = Vec::new();
    let branch = git_line(&["rev-parse", "--abbrev-ref", "HEAD"]).unwrap_or_default();
    let mut selected: Option<work::Affected> = None;
    let mut log = RowLog::open(root, via);
    if let Some(host) = &confined {
        // Never the session's tree, where a link could send the ledger anywhere.
        log.target = host.session.git_dir.join("spira-confined");
    }
    for row in &rows {
        if list_only {
            println!("{}: {} (budget {} ms)", row.name, row.run, row.budget_ms);
            continue;
        }
        println!("== {}: {}", row.name, row.run);
        let clock = work::RowClock::start(&work::monotonic);
        let none = work::Affected::Crates(Vec::new());
        let scope = if row.run.contains(work::AFFECTED) {
            &*selected.get_or_insert_with(|| match &mut confined {
                Some(host) => confined_scope(host.session, work::CHECKS_BASE),
                None => affected_scope(work::CHECKS_BASE),
            })
        } else {
            &none
        };
        let record_file = log.record_file(&row.name);
        let _ = std::fs::remove_file(&record_file);
        log.open_ledger();
        let placed = confined.as_ref().map(|h| h.session.record_path());
        let argv = work::check_argv(
            &row.run,
            scope,
            &branch,
            placed.as_deref().unwrap_or(&record_file),
        );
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
                log.row(row, None, &clock, &record_file);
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
            log.row(row, None, &clock, &record_file);
            continue;
        };
        let applying = work::apply::applies(&row.run);
        let mut ran = None;
        let mut left = Vec::new();
        let out = if let Some(host) = &mut confined {
            if applying && !host.uncommitted.is_empty() {
                println!("-- {}: FAIL (this row commits what it changes, so it does not start over uncommitted changes to {}; commit them and run the checks again)", row.name, host.uncommitted.join(", "));
                failed.push(row.name.clone());
                log.row(row, None, &clock, &record_file);
                continue;
            }
            match host.session.row(row, &argv) {
                Ok(r) => {
                    let out = std::process::Output {
                        status: std::process::ExitStatus::from_raw(r.rc << 8),
                        stdout: r.output.clone().into_bytes(),
                        stderr: Vec::new(),
                    };
                    ran = Some(r);
                    Ok(out)
                }
                Err(why) => {
                    println!(
                        "-- {}: FAIL ({})",
                        row.name,
                        work::confined::cannot_run(&[&row.name], &why)
                    );
                    failed.push(row.name.clone());
                    log.row(row, None, &clock, &record_file);
                    continue;
                }
            }
        } else {
            let dirs = work::row_dirs(shell, work::trusted::process_dirs(false));
            let exe = match work::row_exe(
                row,
                || work::row_program(root, prog, shell, &dirs),
                |pkg| build_from_worktree(root, row, pkg, &dirs, shell),
            ) {
                Ok((path, true)) => {
                    println!("built from worktree: {}", path.display());
                    path
                }
                Ok((path, false)) => {
                    println!("resolved: {}", path.display());
                    path
                }
                Err(why) => {
                    println!("-- {}: FAIL ({why})", row.name);
                    failed.push(row.name.clone());
                    log.row(row, None, &clock, &record_file);
                    continue;
                }
            };
            if let Some(e) = applying.then(|| work::apply::ready(root).err()).flatten() {
                println!("-- {}: FAIL ({e})", row.name);
                failed.push(row.name.clone());
                log.row(row, None, &clock, &record_file);
                continue;
            }
            let path_env = work::trusted::join_path(&dirs);
            let shell_vars = work::row_vars(shell, &log.bead);
            let mut run = |args: &[String], budget_ms: u64| {
                let path = std::ffi::OsStr::new(&path_env);
                let (out, more) =
                    work::run_row(&exe, args, root, path, &shell_vars, budget_ms, None)?;
                left.extend(more);
                Ok::<_, std::io::Error>(out)
            };
            if prog == "cargo" {
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_millis(row.budget_ms);
                let cargo = |argv: &[String]| {
                    // What is left of the row's budget.
                    let spare = deadline.saturating_duration_since(std::time::Instant::now());
                    let out = run(argv.get(1..).unwrap_or_default(), spare.as_millis() as u64)?;
                    gate::units::record(&log.target, &String::from_utf8_lossy(&out.stdout));
                    Ok(out)
                };
                run_cargo_row(root, row, &argv, scope, cargo)
            } else {
                run(rest, row.budget_ms)
            }
        };
        match out {
            Ok(o) => {
                print!("{}", String::from_utf8_lossy(&o.stdout));
                let err = String::from_utf8_lossy(&o.stderr);
                eprint!("{err}");
                print!("{}", work::left_running(&row.name, &left));
                log.row(row, o.status.code(), &clock, &record_file);
                // A run cut at its budget has not verified what it wrote, so none of it is committed.
                if applying && !work::cut_at_budget(o.status.code()) {
                    let committed = match (&mut confined, &ran) {
                        (Some(host), Some(ran)) => {
                            work::apply::commit_confined(host.session, &ran.tree, &row.name).map(
                                |made| match made {
                                    Some((tip, paths)) => {
                                        host.session.source.commit = tip;
                                        paths
                                    }
                                    None => Vec::new(),
                                },
                            )
                        }
                        _ => work::apply::commit(root, &log.bead, &row.name),
                    };
                    match committed {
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
                            let crates = match &mut confined {
                                Some(host) => {
                                    match confined_scope(host.session, work::CHECKS_BASE) {
                                        work::Affected::Crates(c)
                                        | work::Affected::Workspace(c) => c,
                                    }
                                }
                                None => selected_crates(work::CHECKS_BASE),
                            };
                            format!(": {}", crates.join(" "))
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
                            said.extend(work::last_said(&row.name, &stdout, &err));
                        }
                    }
                }
            }
            Err(e) => {
                print!("{}", work::left_running(&row.name, &left));
                println!("-- {}: FAIL (could not run: {e})", row.name);
                failed.push(row.name.clone());
                log.row(row, None, &clock, &record_file);
            }
        }
    }
    if failed.is_empty() {
        match &confined {
            Some(host) => host.session.record(&waived_tests),
            None if !list_only && !deferred => record_checks_pass(),
            None => {}
        }
        (0, waived_tests)
    } else {
        eprintln!("work checks: failed: {}", failed.join(", "));
        said.iter().for_each(|l| eprintln!("{l}"));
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
        clock: &work::RowClock,
        record_file: &std::path::Path,
    ) {
        let ran_s = clock.secs();
        let record: Option<gate::unitrecord::UnitRecord> = std::fs::read_to_string(record_file)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok());
        let staged = row.deferred_to.is_some();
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

/// [`affected_scope`] of the commit under test: the diff is read on the host, the workspace from
/// cargo confined, and the sources from a checkout no container wrote.
fn confined_scope(session: &mut work::confined::Session, base: &str) -> work::Affected {
    let scan = session
        .git_dir
        .join("spira-confined")
        .join(format!("scan-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scan);
    let range = format!("{base}...{}", session.source.commit);
    let selected = testenv::confined::git(
        &session.source.repo,
        &[],
        &["diff", "--raw", "-z", "--no-renames", &range],
    )
    .and_then(|diff| {
        testenv::confined::checkout(&session.source, &scan)?;
        work::affected_scope(diff.as_bytes(), &session.metadata(&scan)?)
    });
    let _ = std::fs::remove_dir_all(&scan);
    selected.unwrap_or_else(|e| {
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
    row: &habits::config::Check,
    package: &str,
    dirs: &[std::path::PathBuf],
    shell: Option<&repo_contract::shell::ShellEnv>,
) -> Result<std::path::PathBuf, String> {
    let target = work::check_target(std::env::var_os("CARGO_TARGET_DIR"), root);
    let secs = row.budget_ms.div_ceil(1000).max(900).to_string();
    let path = target.join("debug").join(package);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot remove the stale {}: {e}", path.display())),
    }
    let argv = work::row_build_argv(Some(package)).expect("a package names a build");
    let mut cargo = spira_config::bounded::bounded_for("cargo", &secs);
    cargo
        .args(&argv[1..])
        .arg("--message-format=json-render-diagnostics")
        .args(spira_config::build::one_shot("dev"))
        .envs(shell.into_iter().flat_map(|s| s.row_vars()))
        .env("PATH", work::trusted::join_path(dirs))
        .env("CARGO_TARGET_DIR", &target)
        .current_dir(root);
    let (built, left) =
        contained::output(&mut cargo).map_err(|e| format!("cannot run cargo: {e}"))?;
    print!("{}", work::left_running(&row.name, &left));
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

fn session_persona() -> String {
    std::env::var("SPIRA_RUNE")
        .ok()
        .filter(|r| !r.is_empty())
        .unwrap_or_else(|| "builder".to_string())
}

/// Programs `work review` and `work checks` will exec that resolve nowhere, named so a missing
/// one is seen on turn one. A row that declares `build` is built by `work checks`, so it is not one.
fn unresolved_programs() -> Vec<String> {
    let dirs = work::trusted::process_dirs(true);
    let mut out = Vec::new();
    let persona = session_persona();
    let persona_agent =
        spira_config::process::spec().and_then(|t| spira_config::persona_agent(&t, &persona));
    let (agent, whose) = match persona_agent {
        Ok(Some(own)) => (Ok(own), format!("persona.{persona}.agent")),
        Ok(None) => (
            spira_config::process::cfg("SPIRA_AGENT"),
            "SPIRA_AGENT".to_string(),
        ),
        Err(e) => {
            out.push(format!(
                "the reviewer's program cannot be judged: persona.{persona}.agent is unreadable ({e})"
            ));
            (Ok(String::new()), String::new())
        }
    };
    match agent {
        // A box's review is run by its host, on the box's own tool.
        _ if in_a_box() => {}
        Ok(a) if !a.is_empty() && work::trusted::resolve(&a, &dirs).is_none() => out.push(format!(
            "the reviewer {a:?} ({whose}) does not resolve; `work review` cannot launch it"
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
        out.extend(work::row_warnings(
            root,
            in_a_box(),
            || flake_shell(root),
            work::trusted::process_dirs(false),
        ));
    }
    out
}
