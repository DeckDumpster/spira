//! A registered Spira executor for one Linux host: the session runs in the item's own worktree.
//! The interface is the "Executors" section of Spira's `dwarf/README.md`; README.md here says how
//! each verb is answered.

mod request;
mod state;
mod verbs;

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str =
    "usage: linux-executor --state <dir> [--adapter <program>] <verb> <request.json>";
/// The exit of a verb this adapter does not answer: a verb it ignored would read as success.
const EXIT_UNKNOWN_VERB: u8 = 2;
const EXIT_FAILED: u8 = 3;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (state, adapter, verb, request) = match args.as_slice() {
        [s, state, verb, request] if s == "--state" => (state, None, verb, request),
        [s, state, a, adapter, verb, request] if s == "--state" && a == "--adapter" => {
            (state, Some(adapter.as_str()), verb, request)
        }
        _ => {
            eprintln!("linux-executor: {USAGE}");
            return ExitCode::from(EXIT_UNKNOWN_VERB);
        }
    };
    let request = match request::Request::read(&PathBuf::from(request)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("linux-executor: {e}");
            return ExitCode::from(EXIT_FAILED);
        }
    };
    let state = state::State::new(PathBuf::from(state));
    let adapter = adapter.unwrap_or(spira_provider_sdk::adapter::PROGRAM);
    match verbs::answer(verb, &request, &state, adapter) {
        Some(Ok(code)) => ExitCode::from(code),
        Some(Err(e)) => {
            eprintln!("linux-executor: {verb}: {e}");
            ExitCode::from(EXIT_FAILED)
        }
        None => {
            eprintln!("linux-executor: unknown verb {verb}");
            ExitCode::from(EXIT_UNKNOWN_VERB)
        }
    }
}
