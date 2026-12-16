//! The adapter program a release ships: it runs a session's tool and prints the session's saga
//! on stdout, which is what a `run` verb owes. The tool's own output goes to stderr.

use std::path::PathBuf;

/// The program's name in a release.
pub const PROGRAM: &str = "saga-adapter";

/// `program` as a path: itself when it names one, else the first of that name on this
/// process's own `PATH`, never the session's.
pub fn resolve(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Some(PathBuf::from(program));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
}

/// The arguments that run the Claude Code session `prog args…` through the program.
pub fn claude_args(prog: &str, args: &[String]) -> Vec<String> {
    ["claude", prog]
        .into_iter()
        .map(String::from)
        .chain(args.iter().cloned())
        .collect()
}
