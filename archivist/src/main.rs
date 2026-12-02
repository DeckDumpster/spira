//! archivist — rescue a full session's unfinished business before it is cleared.
//! Replaces spira/archivist.sh (DESIGN.md).
//!
//!   archivist sweep            every live session; archive the ones that have drifted
//!   archivist list             what the sweep can see, and what it would do about each
//!   archivist now [<session>]  archive one session now, whatever its context
//!   archivist mark <s> <state> [<n>]   the running archivist's own progress writes
//!   archivist state [<s>]      print what the status line and the dashboard are reading
//!   archivist digest <t> [<from-turn>] [--full]
//!                              the transcript rendered small enough for an agent to read
//!   archivist record <line>    register one durably-filed finding for today's digest
//!   archivist claim <s> <key> [--ask <question> [--bead <id>]...]
//!                              take the right to file one item (exit 3: already filed;
//!                              exit 4: --ask is held by an open ask or the session itself)
//!   archivist progress <s> <turn>   advance the covered mark: everything to <turn> is handled
//!   archivist digest-send      mail today's digest (at most once a day) and empty the queue

use std::path::{Path, PathBuf};

use archivist::config;
use archivist::digest;
use archivist::run;
use archivist::seam::{locate_home, RealSeam};

fn usage() -> ! {
    eprintln!("usage: archivist sweep|list|now|mark|state|digest|record|claim|progress|digest-send ...");
    std::process::exit(2);
}

fn die(msg: &str) -> ! {
    eprintln!("archivist: {msg}");
    std::process::exit(1);
}

fn real_seam() -> (RealSeam, PathBuf) {
    let exe = std::env::current_exe().unwrap_or_else(|_| "archivist".into());
    let home = locate_home(std::env::var("SPIRA_HOME").ok().as_deref(), &exe).unwrap_or_else(|| die("cannot find lib.sh (set SPIRA_HOME)"));
    let lib_sh = home.join("lib.sh");
    let cfg = resolve_cfg();
    (RealSeam { lib_sh, meter: cfg.meter(), own_dir: cfg.claude_config_dir }, home)
}

fn main() {
    spira_otel::metrics::process::begin_with("archivist", || spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok());
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `case "${1:-sweep}"` — no argument at all defaults to a sweep.
    let (cmd, rest): (String, Vec<String>) = match args.split_first() {
        Some((c, r)) => (c.clone(), r.to_vec()),
        None => ("sweep".to_string(), Vec::new()),
    };
    spira_otel::metrics::process::operation(&cmd);
    dispatch(&cmd, &rest);
    spira_otel::metrics::process::finish(0);
}

/// `config::resolve()` (the one door, `spira_config::process::cfg`/`cfg_parse`) or a named
/// refusal — never a default.
fn resolve_cfg() -> config::Env {
    config::resolve().unwrap_or_else(|e| die(&e))
}

fn dispatch(cmd: &str, rest: &[String]) {
    match cmd {
        "sweep" => {
            let (seam, _home) = real_seam();
            let cfg = resolve_cfg();
            let arc = Path::new(&cfg.run).join("archivist");
            run::sweep(&seam, &cfg, &arc);
        }
        "list" => {
            let (seam, _home) = real_seam();
            let cfg = resolve_cfg();
            let arc = Path::new(&cfg.run).join("archivist");
            print!("{}", run::list(&seam, &cfg, &arc));
        }
        "now" => {
            let (seam, _home) = real_seam();
            let cfg = resolve_cfg();
            let arc = Path::new(&cfg.run).join("archivist");
            let rc = run::now_cmd(&seam, &cfg, &arc, rest.first().map(String::as_str));
            std::process::exit(rc);
        }
        "mark" => {
            let sid = rest.first().unwrap_or_else(|| die("mark needs a session"));
            let st = rest.get(1).unwrap_or_else(|| die("mark needs a state"));
            let arc = run_arc_dir();
            if let Err(e) = run::mark(&arc, sid, st, rest.get(2).map(String::as_str)) {
                die(&e);
            }
        }
        "state" => {
            let arc = run_arc_dir();
            print!("{}", run::state_cmd(&arc, rest.first().map(String::as_str)));
        }
        "digest" => {
            let tp = rest.first().unwrap_or_else(|| die("digest needs a transcript"));
            let from: u64 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            let full = rest.iter().any(|a| a == "--full");
            let text = std::fs::read_to_string(tp).unwrap_or_else(|e| die(&format!("digest: cannot read {tp}: {e}")));
            print!("{}", digest::render(&text, from, full));
        }
        "record" => {
            let line = rest.first().unwrap_or_else(|| die("record needs a line: <where the finding now lives>: <what it is>"));
            let arc = run_arc_dir();
            if let Err(e) = run::digest_record(&arc, line) {
                die(&e.to_string());
            }
        }
        "claim" => {
            let sid = rest.first().unwrap_or_else(|| die("claim needs a session"));
            let key = rest.get(1).unwrap_or_else(|| die("claim needs a key"));
            let mut question = None;
            let mut beads = Vec::new();
            let mut it = rest.iter().skip(2);
            while let Some(a) = it.next() {
                let v = it.next().unwrap_or_else(|| die(&format!("{a} needs a value")));
                match a.as_str() {
                    "--ask" => question = Some(v.clone()),
                    "--bead" => beads.push(v.clone()),
                    _ => die(&format!("claim: unknown argument {a}")),
                }
            }
            let Some(question) = question else {
                match run::claim(&run_arc_dir(), sid, key) {
                    Ok(true) => return,
                    Ok(false) => {
                        eprintln!("archivist: already filed: {key}");
                        std::process::exit(3);
                    }
                    Err(e) => die(&e),
                }
            };
            let cfg = config::resolve().unwrap_or_else(|e| die(&e));
            let label = spira_config::process::cfg("SPIRA_ASK_LABEL").unwrap_or_else(|e| die(&e));
            let listed = spira_config::bounded::bounded("work").args(["list", "--label", &label, "--json"]).stdin(std::process::Stdio::null()).output();
            let open = match listed {
                Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
                _ => {
                    eprintln!("archivist: cannot list open asks; checking the transcript only");
                    String::new()
                }
            };
            let tp = archivist::transcripts::find_transcript(Path::new(&cfg.token_projects), sid);
            match run::claim_ask(&run_arc_dir(), sid, key, &run::AskQuery { question: &question, beads: &beads }, &open, tp.as_deref(), run::now_epoch()) {
                Ok(claim) => {
                    match &claim {
                        run::AskClaim::File => {}
                        run::AskClaim::AlreadyFiled => eprintln!("archivist: already filed: {key}"),
                        run::AskClaim::Held(why) => eprintln!("archivist: not filing, already covered: {why}"),
                    }
                    if claim.exit_code() != 0 {
                        std::process::exit(claim.exit_code());
                    }
                }
                Err(e) => die(&e),
            }
        }
        "progress" => {
            let sid = rest.first().unwrap_or_else(|| die("progress needs a session"));
            let turn: u64 = rest.get(1).and_then(|s| s.parse().ok()).unwrap_or_else(|| die("progress needs a turn number"));
            if let Err(e) = run::progress(&run_arc_dir(), sid, turn) {
                die(&e);
            }
        }
        "digest-send" => {
            let (seam, _home) = real_seam();
            let tz = spira_config::process::cfg("SPIRA_TZ").unwrap_or_else(|e| die(&e));
            let arc = run_arc_dir();
            if run::digest_send(&seam, &arc, &tz).is_err() {
                std::process::exit(1);
            }
        }
        _ => usage(),
    }
}

/// `mark`/`state`/`record` only need `$SPIRA_RUN/archivist` — `SPIRA_RUN` is a registered
/// config key (spira/conf.d), resolved straight from `$SPIRA_TOML` through the one door;
/// unlike the old lib.sh seam, this does not depend on whether the process environment
/// happens to export it.
fn run_arc_dir() -> PathBuf {
    let run_dir = spira_config::process::cfg("SPIRA_RUN").unwrap_or_else(|e| die(&e));
    Path::new(&run_dir).join("archivist")
}
