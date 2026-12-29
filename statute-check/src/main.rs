use spira_store::lc_call::LcClient;
use statute_check::chat;
use statute_check::doors::{self, Registry};
use statute_check::hook::{self, Inputs};
use statute_check::{load_shelf, rank, render, Vocab, DEFAULT_MAX};
use std::io::Read;
use std::path::PathBuf;

const USAGE: &str = "usage: statute-check [opts] <description...>\n       statute-check [opts] --command <cmdline> [--context <text>]\n       statute-check hook [--call] [opts]    (PreToolUse payload, or call-started line, on stdin)\n       statute-check hook --compacted [opts]    (PostCompact payload on stdin)\n       statute-check hook --stop [opts]    (Stop payload on stdin)\n\nopts: --dir <shelf>  --vocab <file>  --max <n>  --state <dir>  --log <file>  --doors <file>  --doors-log <file>\nPrints the statutes in force that govern the text, best first, each in full. Exit 1 when none\ngovern it; exit 2 when the shelf cannot be read.";

struct Opts {
    dir: Option<PathBuf>,
    vocab: Option<PathBuf>,
    state: Option<PathBuf>,
    log: Option<PathBuf>,
    doors: Option<PathBuf>,
    doors_log: Option<PathBuf>,
    max: usize,
    command: Option<String>,
    /// `--call`: the hook's stdin is a call-started line, not a PreToolUse payload.
    call: bool,
    /// `--compacted`: the session's context was compacted.
    compacted: bool,
    /// `--stop`: the session has replied.
    stop: bool,
    context: String,
    words: Vec<String>,
}

fn parse(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        dir: None,
        vocab: None,
        state: None,
        log: None,
        doors: None,
        doors_log: None,
        max: DEFAULT_MAX,
        command: None,
        call: false,
        compacted: false,
        stop: false,
        context: String::new(),
        words: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match a.as_str() {
            "--dir" => o.dir = Some(val("--dir")?.into()),
            "--vocab" => o.vocab = Some(val("--vocab")?.into()),
            "--state" => o.state = Some(val("--state")?.into()),
            "--log" => o.log = Some(val("--log")?.into()),
            "--doors" => o.doors = Some(val("--doors")?.into()),
            "--doors-log" => o.doors_log = Some(val("--doors-log")?.into()),
            "--max" => {
                o.max = val("--max")?
                    .parse()
                    .map_err(|_| "--max needs a number".to_string())?
            }
            "--call" => o.call = true,
            "--compacted" => o.compacted = true,
            "--stop" => o.stop = true,
            "--command" => o.command = Some(val("--command")?),
            "--context" => o.context = val("--context")?,
            "-h" | "--help" => return Err(String::new()),
            _ => o.words.push(a.clone()),
        }
    }
    Ok(o)
}

fn cfg_path(explicit: &Option<PathBuf>, key: &str, tail: &str) -> Result<PathBuf, String> {
    if let Some(p) = explicit {
        return Ok(p.clone());
    }
    let v = spira_config::process::cfg(key)?;
    Ok(if tail.is_empty() {
        PathBuf::from(v)
    } else {
        PathBuf::from(v).join(tail)
    })
}

fn vocab_of(o: &Opts) -> Vocab {
    o.vocab
        .clone()
        .map(Ok)
        .unwrap_or_else(|| {
            spira_config::resolve::locate_home_for_process().map(|h| h.join("statute-vocab"))
        })
        .and_then(|p| Vocab::load(&p))
        .unwrap_or_else(|e| {
            eprintln!("statute-check: {e}; ranking without synonyms");
            Vocab::default()
        })
}

fn doors_of(o: &Opts) -> Option<Registry> {
    let loaded = o
        .doors
        .clone()
        .map(Ok)
        .unwrap_or_else(|| {
            spira_config::resolve::locate_home_for_process().map(|h| h.join("doors.toml"))
        })
        .and_then(|p| std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display())))
        .and_then(|t| doors::parse(&t));
    loaded
        .map_err(|e| {
            eprintln!("statute-check: {e}; resources are not being matched to their tools")
        })
        .ok()
}

/// Exit 2 refuses a call that cannot be judged.
fn unread(why: &str) -> i32 {
    eprintln!("statute-check: refused: {why}");
    2
}

fn persona() -> Option<String> {
    std::env::var("SPIRA_RUNE").ok().filter(|r| !r.is_empty())
}

/// The open questions; a list that cannot be read exempts no reply.
fn open_asks() -> Vec<String> {
    let read = spira_store::lifecycle_row::lc_bin()
        .and_then(|bin| LcClient::for_bin(&bin))
        .and_then(|c| {
            c.within(std::time::Duration::from_secs(10))
                .call(&["list-asks", "--state", "OPEN"])
                .map_err(|e| e.to_string())
        })
        .and_then(|r| match r.code {
            0 => spira_store::asks::parse(&r.text()),
            code => Err(format!("list-asks exited {code}: {}", r.text())),
        });
    match read {
        Ok(asks) => asks.into_iter().map(|a| a.ask_id).collect(),
        Err(e) => {
            eprintln!("statute-check: the open questions cannot be read: {e}");
            Vec::new()
        }
    }
}

fn run_stop(raw: &str) -> i32 {
    let out = chat::hook(
        raw,
        persona().as_deref(),
        &|| cfg_path(&None, "SPIRA_RUN", ""),
        &open_asks,
        std::time::SystemTime::now(),
    );
    if let Some(out) = out {
        print!("{out}");
    }
    0
}

fn run_hook(o: &Opts) -> i32 {
    let mut raw = String::new();
    if let Err(e) = std::io::stdin().read_to_string(&mut raw) {
        return unread(&format!("an input that cannot be read: {e}"));
    }
    if o.stop {
        return run_stop(&raw);
    }
    if o.compacted {
        let done = saga_claude::hook_session(&raw).and_then(|session| {
            let state = cfg_path(&o.state, "SPIRA_RUN", "statute-check")?;
            hook::compacted(&state, &session).map_err(|e| format!("{}: {e}", state.display()))
        });
        return match done {
            Ok(()) => 0,
            Err(why) => unread(&why),
        };
    }
    let read = if o.call {
        saga::Call::read(&raw)
    } else {
        saga_claude::hook_call(&raw)
    };
    let call = match read {
        Ok(c) => c,
        Err(why) => return unread(&why),
    };
    let command = match call.command() {
        Ok(Some(c)) => c,
        Ok(None) => return 0,
        Err(why) => return unread(&why),
    };
    let command = command.as_str();
    let doors = doors_of(o);
    let cwd = call.cwd().unwrap_or("");
    let found = hook::find(command, doors.as_ref());
    let persona = persona();
    let own_bead = std::env::var("SPIRA_WORK_BEAD_ID")
        .ok()
        .filter(|b| !b.is_empty());
    let barred = persona.as_deref() == Some("mender")
        && !statute_check::mender_fence::offences(command, own_bead.as_deref(), cwd).is_empty();
    if found.classes.is_empty() && found.used_doors.is_empty() && !barred {
        return 0;
    }
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "statute-check",
        "hook",
    );
    let shelf = cfg_path(&o.dir, "SPIRA_STATUTE_DIR", "").and_then(|d| load_shelf(&d));
    let state = cfg_path(&o.state, "SPIRA_RUN", "statute-check");
    let log = cfg_path(&o.log, "SPIRA_RUN", "statute-check/overrides.log");
    let doors_log = cfg_path(&o.doors_log, "SPIRA_RUN", "doors.log");
    let (Ok(state), Ok(log), Ok(doors_log)) = (state, log, doors_log) else {
        println!("{}", hook::response(&hook::Outcome::Block("statute-check: SPIRA_RUN is not resolvable, so what a session has been shown cannot be kept; a decision is not made unread.".into())));
        return 0;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let env_override = std::env::var(hook::OVERRIDE).ok();
    let session = call
        .session
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| hook::ANONYMOUS.into());
    let agent = (!o.call).then(|| saga_claude::hook_agent(&raw)).flatten();
    // A persona's tool list admits `work`; the Concierge has no bead to run it from.
    let reader = match persona.as_deref() {
        Some(p) if p != "concierge" => "work law".to_string(),
        _ => cfg_path(&None, "SPIRA_RELEASE", "rule.sh").map_or_else(
            |_| "rule.sh show".to_string(),
            |p| format!("{} show", p.display()),
        ),
    };
    let outcome = hook::decide(
        &Inputs {
            command,
            description: call
                .input
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            session: &session,
            agent: agent.as_deref(),
            reader: &reader,
            persona: persona.as_deref().unwrap_or("unknown"),
            own_bead: own_bead.as_deref(),
            cwd,
            env_override: env_override.as_deref(),
            now,
            state_dir: &state,
            log: &log,
            doors_log: &doors_log,
        },
        &shelf,
        &vocab_of(o),
        doors.as_ref(),
    );
    print!("{}", hook::response(&outcome));
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (hook_mode, rest) = match args.first().map(String::as_str) {
        Some("hook") => (true, &args[1..]),
        _ => (false, &args[..]),
    };
    let o = match parse(rest) {
        Ok(o) => o,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("statute-check: {e}");
            }
            eprintln!("{USAGE}");
            spira_otel::metrics::process::finish_and_exit(2);
        }
    };
    if hook_mode {
        spira_otel::metrics::process::finish_and_exit(run_hook(&o));
    }
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "statute-check",
        "rank",
    );
    let query = match &o.command {
        Some(c) => format!("{c} {}", o.context),
        None => o.words.join(" "),
    };
    if query.trim().is_empty() {
        eprintln!("{USAGE}");
        spira_otel::metrics::process::finish_and_exit(2);
    }
    let shelf = match cfg_path(&o.dir, "SPIRA_STATUTE_DIR", "").and_then(|d| load_shelf(&d)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("statute-check: refusing: {e}");
            spira_otel::metrics::process::finish_and_exit(2);
        }
    };
    let hits = rank(&shelf, &vocab_of(&o), &query, o.max);
    if hits.is_empty() {
        eprintln!("statute-check: no statute in force governs this text");
        spira_otel::metrics::process::finish_and_exit(1);
    }
    print!("{}", render(&hits));
    spira_otel::metrics::process::finish_and_exit(0);
}
