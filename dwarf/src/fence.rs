//! What each of `dwarf`'s fences does around its judgement. The hook command is a parent that
//! judges in a child of itself and refuses unless the child gives a verdict, because Claude Code
//! runs a call whose hook dies or times out.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use saga::Call;

/// The first argument of the judging child.
const JUDGE: &str = "--judge";
/// The argument that says stdin is a call-started line, not a PreToolUse payload.
pub const CALL: &str = "--call";
const ALLOW: i32 = 10;
const BLOCK: i32 = 11;
/// Under the timeout the hook is registered with.
const DEADLINE: Duration = Duration::from_secs(25);

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Allow,
    Block(String),
    /// The call could not be judged, and why.
    Unread(String),
}

/// The exit status of `dwarf <verb> [args…]`, a fence's hook command.
pub fn run(
    verb: &str,
    args: &[String],
    judge: impl FnOnce(Result<Call, String>) -> Verdict,
) -> i32 {
    match args.split_first() {
        Some((first, rest)) if first == JUDGE => judge_here(verb, rest, judge),
        _ => guard(verb, args),
    }
}

fn refuse(verb: &str, why: &str) -> i32 {
    eprintln!("dwarf {verb}: refused: {why}");
    2
}

fn judge_here(
    verb: &str,
    args: &[String],
    judge: impl FnOnce(Result<Call, String>) -> Verdict,
) -> i32 {
    let mut raw = String::new();
    let read = std::io::stdin()
        .read_to_string(&mut raw)
        .map_err(|e| format!("an input that cannot be read: {e}"))
        .and_then(|_| {
            if args.iter().any(|a| a == CALL) {
                Call::read(&raw)
            } else {
                saga_claude::hook_call(&raw)
            }
        });
    match judge(read) {
        Verdict::Allow => ALLOW,
        Verdict::Block(reason) => {
            println!(
                "{}",
                serde_json::json!({"decision": "block", "reason": reason})
            );
            BLOCK
        }
        Verdict::Unread(why) => refuse(verb, &why),
    }
}

extern "C" fn killed(_: libc::c_int) {
    const SAID: &[u8] = b"dwarf fence: killed while judging the call; refused\n";
    // SAFETY: write and _exit are async-signal-safe.
    unsafe {
        libc::write(2, SAID.as_ptr().cast(), SAID.len());
        libc::_exit(2);
    }
}

fn guard(verb: &str, args: &[String]) -> i32 {
    let handler = killed as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only calls async-signal-safe functions.
    unsafe {
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::signal(signal, handler);
        }
    }
    let spawned = std::env::current_exe().and_then(|exe| {
        #[allow(
            clippy::disallowed_methods,
            reason = "a hook's own judging child: no scheduler task starts it"
        )]
        Command::new(exe)
            .arg(verb)
            .arg(JUDGE)
            .args(args)
            .stdout(Stdio::piped())
            .spawn()
    });
    let child = match spawned {
        Ok(c) => c,
        Err(e) => return refuse(verb, &format!("its judge cannot be started: {e}")),
    };
    let pid = child.id() as libc::pid_t;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let Ok(Ok(out)) = rx.recv_timeout(DEADLINE) else {
        // SAFETY: the child has not been reaped, so the pid is still its own.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        return refuse(verb, "judging the call did not finish");
    };
    match out.status.code() {
        Some(ALLOW | BLOCK) => {
            if std::io::stdout().write_all(&out.stdout).is_err() {
                return refuse(verb, "its verdict cannot be written");
            }
            0
        }
        Some(2) => 2,
        _ => refuse(
            verb,
            &format!("judging the call ended without a verdict ({})", out.status),
        ),
    }
}
