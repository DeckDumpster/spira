//! `spira-sub <run|add|set|drop|list|follow|channel|hello>` — see `spira-sub -h`.

use std::fs::File;
use std::io::BufReader;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use ports::{Clock, VirtualClock, WallClock};
use spira_config::process::{cfg, cfg_parse};
use spira_otel::metrics::MetricsSink;
use spira_pub::topics;
use spira_sub::cli::{self, Command, Parsed};
use spira_sub::client;
use spira_sub::mcp::{self, Session};
use spira_sub::protocol::{Reply, Request};
use spira_sub::run::{self, Options};

const FAILED: u8 = 1;
const REFUSED: u8 = 2;

fn fail(code: u8, why: &str) -> u8 {
    eprintln!("spira-sub: {why}");
    code
}

fn main() -> ExitCode {
    if spira_config::verbs::answered(cli::VERBS) {
        return ExitCode::SUCCESS;
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let parsed = cli::parse(&argv);
    if parsed == Ok(Parsed::Help) {
        print!("{}", cli::HELP);
        return ExitCode::SUCCESS;
    }
    spira_otel::metrics::process::begin_with("spira-sub", || cfg("SPIRA_METRICS_ENDPOINT").ok());
    let code = match parsed {
        Ok(Parsed::Command { name, command }) => {
            spira_otel::metrics::process::operation(argv.first().map_or("run", String::as_str));
            dispatch(name, command)
        }
        Ok(Parsed::Help) => 0,
        Err(why) => fail(REFUSED, &why),
    };
    spira_otel::metrics::process::finish(i32::from(code));
    ExitCode::from(code)
}

fn control_dir() -> Result<PathBuf, String> {
    spira_config::sub::control_dir(&cfg("SPIRA_RUN")?, &cfg).map(PathBuf::from)
}

fn session_start(run: &std::path::Path) -> u8 {
    let mut payload = String::new();
    if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut payload) {
        return fail(FAILED, &format!("cannot read the payload: {e}"));
    }
    let record = spira_sub::transcript::read_record(run);
    let verdict = spira_sub::session_start::decide(
        record.as_ref(),
        &spira_sub::session_start::parse(&payload),
    );
    print!("{}", spira_sub::session_start::render(&verdict));
    0
}

fn dispatch(name: String, command: Command) -> u8 {
    if let Command::SessionStart { run } = &command {
        return session_start(std::path::Path::new(run));
    }
    let control_dir = match control_dir() {
        Ok(dir) => dir,
        Err(why) => return fail(REFUSED, &why),
    };
    let socket = run::socket_path(&control_dir, &name);
    let request = match command {
        Command::Run => return serve(name, control_dir),
        Command::Follow => {
            let mut note = |what: &str| eprintln!("spira-sub: {name}: {what}");
            return match client::follow(&socket, &mut std::io::stdout(), &mut note) {
                Ok(()) => 0,
                Err(why) => fail(FAILED, &why),
            };
        }
        Command::Channel { resumed } => return channel(name, socket, resumed),
        Command::SessionStart { .. } => unreachable!("answered before the control directory"),
        Command::Hello => Request::Hello,
        Command::Adopt { session } => Request::Adopt { session },
        // Judged before the client is looked for, so a bad filter is refused with it down.
        Command::Add { filter, .. } if !topics::filter_is_well_formed(&filter) => {
            return fail(REFUSED, &spira_sub::core::malformed(&filter))
        }
        Command::Add {
            filter,
            note,
            once,
            batch_s,
        } => Request::Add {
            filter,
            note,
            once,
            batch_s,
        },
        Command::Set { id, batch_s } => Request::Set { id, batch_s },
        Command::Drop { id } => Request::Drop { id },
        Command::List => Request::List,
    };
    match client::call(&socket, &request) {
        Ok(Reply::Done { out, warning }) => {
            if let Some(warning) = warning {
                eprintln!("spira-sub: {warning}");
            }
            if !out.is_empty() {
                println!("{}", out.trim_end());
            }
            0
        }
        Ok(Reply::Refused(why)) => fail(REFUSED, &why),
        Ok(Reply::Failed(why)) | Err(why) => fail(FAILED, &why),
    }
}

/// The session the channel feeds; `None` outside the Concierge, which only the launcher marks.
fn session(name: &str, socket: PathBuf) -> Result<Option<Session>, String> {
    if std::env::var(spira_config::CONCIERGE_ENV).as_deref() != Ok("1") {
        return Ok(None);
    }
    let command = std::env::args()
        .next()
        .ok_or("started with no command name")?;
    Ok(Some(Session {
        name: name.to_string(),
        command,
        socket,
        run: cfg("SPIRA_RUN")?.into(),
        projects: cfg("SPIRA_TOKEN_PROJECTS")?.into(),
    }))
}

fn channel(name: String, socket: PathBuf, resumed: Option<String>) -> u8 {
    let session = match session(&name, socket) {
        Ok(session) => session,
        Err(why) => return fail(REFUSED, &why),
    };
    let outside = session.is_none();
    let note = Arc::new(move |what: &str| eprintln!("spira-sub: {name}: {what}"));
    if outside {
        note("SPIRA_CONCIERGE is not 1, so this is not the Concierge: no channel is declared and no delivery is taken");
    }
    // The descriptor itself: `Stdin` buffers, and what it held would not reach a successor.
    let stdin = match std::io::stdin().as_fd().try_clone_to_owned() {
        Ok(stdin) => File::from(stdin),
        Err(e) => return fail(FAILED, &format!("cannot read from the client: {e}")),
    };
    match mcp::serve(
        session,
        resumed.as_deref(),
        BufReader::new(stdin),
        std::io::stdout(),
        note,
    ) {
        Ok(()) => 0,
        Err(why) => fail(FAILED, &why),
    }
}

fn seen() -> Result<run::Seen, String> {
    let named = |key: &str| cfg(key).map_err(|why| format!("cannot resolve {key}: {why}"));
    Ok(run::Seen {
        mail_root: named("SPIRA_MAIL")?.into(),
        mailboxes: mail::maildir::reader_mailboxes(&named("SPIRA_MAIL_READERS")?),
    })
}

fn gone_grace() -> Result<Duration, String> {
    const KEY: &str = "SPIRA_SUB_GONE_GRACE_SECS";
    cfg_parse(KEY)
        .map(Duration::from_secs)
        .map_err(|why| format!("cannot resolve {KEY}: {why}"))
}

fn serve(name: String, control_dir: PathBuf) -> u8 {
    let broker = cfg("SPIRA_RUN").and_then(|run| spira_config::broker::socket_path(&run, &cfg));
    let broker = match broker {
        Ok(broker) => PathBuf::from(broker),
        Err(why) => return fail(REFUSED, &why),
    };
    let run = match cfg("SPIRA_RUN") {
        Ok(run) => PathBuf::from(run),
        Err(why) => return fail(REFUSED, &why),
    };
    let seen = match seen() {
        Ok(seen) => seen,
        Err(why) => return fail(REFUSED, &why),
    };
    let gone_grace = match gone_grace() {
        Ok(grace) => grace,
        Err(why) => return fail(REFUSED, &why),
    };
    let clock: Arc<dyn Clock> = match spira_config::vtime::override_epoch() {
        Some(secs) => Arc::new(VirtualClock::new(secs.saturating_mul(1000))),
        None => Arc::new(WallClock),
    };
    let metrics = cfg("SPIRA_METRICS_ENDPOINT")
        .ok()
        .map(|e| MetricsSink::for_component(Some(&e), "spira-sub"));
    match run::run(Options {
        name,
        broker,
        control_dir,
        run,
        clock,
        metrics,
        seen,
        gone_grace,
    }) {
        Ok(()) => 0,
        Err(why) => fail(FAILED, &why),
    }
}
