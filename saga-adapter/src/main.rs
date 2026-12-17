//! `saga-adapter claude <prog> [args…]`: runs the tool with this process's environment and the
//! task on stdin, and prints the session's saga. The tool's own output goes to stderr, where it
//! is kept as evidence.
//!
//! `saga-adapter acp [options] -- <prog> [args…]`: the same for a tool that speaks the Agent Client
//! Protocol, with the task on stdin; the saga goes to `--saga <file>`, else stdout. Options:
//! `--ask-mode <id>`, `--system-bytes <n>` (the input begins with that much of the persona's instructions), `--cwd <dir>` (the work tree as the tool sees it, else
//! this directory), `--silence-secs <n>`, `--work-mail <dir>`, `--fence <command>` (repeated).
//!
//! `saga-adapter call [--claude]`: the call on stdin (with `--claude`, a PreToolUse payload) as
//! shell assignments for a fence written in shell. Exit 3 names what of it cannot be read.

use saga::{Call, Told};
use saga_claude::Translator;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

mod acp;

const USAGE: &str = "usage: saga-adapter claude <program> [args...] | saga-adapter acp [options] -- <program> [args...] | saga-adapter call [--claude]";

static CHILD: AtomicI32 = AtomicI32::new(0);

extern "C" fn forward(signal: libc::c_int) {
    let pid = CHILD.load(Ordering::SeqCst);
    if pid > 0 {
        // SAFETY: kill is async-signal-safe.
        unsafe { libc::kill(pid, signal) };
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn emit(out: &mut impl Write, entries: Vec<saga::Entry>) -> std::io::Result<()> {
    for e in entries {
        out.write_all(e.line().as_bytes())?;
    }
    out.flush()
}

fn forward_signals_to(child: &std::process::Child) {
    CHILD.store(child.id() as i32, Ordering::SeqCst);
    let handler = forward as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only calls kill.
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
}

fn claude(prog: &str, args: &[String]) -> std::io::Result<u8> {
    let mut out = std::io::stdout().lock();
    let mut translator = Translator::default();
    emit(&mut out, translator.open(now_ms()))?;
    let mut child = match Command::new(prog).args(args).stdout(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("saga-adapter: cannot start {prog}: {e}");
            return Ok(127);
        }
    };
    forward_signals_to(&child);
    let mut lines = BufReader::new(child.stdout.take().expect("piped"));
    let mut line = Vec::new();
    loop {
        line.clear();
        match lines.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
        let _ = std::io::stderr().write_all(&line);
        let added = translator.written(&String::from_utf8_lossy(&line), now_ms());
        out.write_all(added.as_bytes())?;
        out.flush()?;
    }
    let status = child.wait()?;
    let code = status.code().unwrap_or_else(|| {
        use std::os::unix::process::ExitStatusExt;
        128 + status.signal().unwrap_or(0)
    });
    Ok(u8::try_from(code).unwrap_or(1))
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\0', "").replace('\'', "'\\''"))
}

fn assignments(call: &Call) -> Result<String, String> {
    let command = call.command()?;
    let paths = call.paths()?;
    let isolation = call
        .input
        .get("isolation")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let vars = [
        ("CALL_KIND", format!("{:?}", call.kind).to_lowercase()),
        ("CALL_NAME", call.name.clone()),
        ("CALL_COMMAND", command.unwrap_or_default()),
        ("CALL_PATHS", paths.join("\n")),
        (
            "CALL_BACKGROUND",
            if call.background == Told::Full(true) {
                "1".into()
            } else {
                String::new()
            },
        ),
        ("CALL_CWD", call.cwd().unwrap_or_default().to_string()),
        ("CALL_ISOLATION", isolation.to_string()),
        (
            "CALL_INPUT",
            serde_json::Value::Object(call.input.clone()).to_string(),
        ),
    ];
    Ok(vars
        .iter()
        .map(|(k, v)| format!("{k}={}\n", quote(v)))
        .collect())
}

fn call(claude: bool) -> u8 {
    let mut raw = String::new();
    let read = std::io::Read::read_to_string(&mut std::io::stdin(), &mut raw)
        .map_err(|e| format!("an input that cannot be read: {e}"));
    let out = read
        .and_then(|_| {
            if claude {
                saga_claude::hook_call(&raw)
            } else {
                Call::read(&raw)
            }
        })
        .and_then(|c| assignments(&c));
    match out {
        Ok(vars) if std::io::stdout().write_all(vars.as_bytes()).is_ok() => 0,
        Ok(_) => 1,
        Err(why) => {
            eprintln!("{why}");
            3
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["call"] => return ExitCode::from(call(false)),
        ["call", "--claude"] => return ExitCode::from(call(true)),
        _ => {}
    }
    spira_otel::metrics::process::begin_with(
        "saga-adapter",
        spira_config::process::metrics_endpoint,
    );
    let code = match args.split_first() {
        Some((tool, rest)) if tool == "claude" && !rest.is_empty() => claude(&rest[0], &rest[1..]),
        Some((tool, rest)) if tool == "acp" => acp::run(rest),
        _ => {
            eprintln!("{USAGE}");
            Ok(2)
        }
    }
    .unwrap_or_else(|e| {
        eprintln!("saga-adapter: {e}");
        1
    });
    spira_otel::metrics::process::finish(i32::from(code));
    ExitCode::from(code)
}
