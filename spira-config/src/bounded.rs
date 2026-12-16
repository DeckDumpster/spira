//! A subprocess that must answer within a deadline, and the tally of the programs this process
//! starts: the provider SDK's, which a registered executor builds against, so a provider and the
//! runtime it runs beside behave alike.

pub use spira_provider_sdk::bounded::*;

/// Whether the program reached this status by running to its own end. The runner's codes (124
/// to 127) and a signal (128+N) are not its answer; 128 itself is git's `fatal:` exit.
pub fn answered(code: Option<i32>) -> bool {
    matches!(code, Some(0..=123 | 128))
}

/// What a failed call said: its stderr, or how it ended when it wrote none.
pub fn failure_words(code: Option<i32>, stderr: &[u8], secs: &str) -> String {
    match String::from_utf8_lossy(stderr).trim() {
        "" => how_it_ended(code, secs),
        said => said.to_string(),
    }
}

/// How a call run under `secs` ended, for a failure that wrote nothing.
pub fn how_it_ended(code: Option<i32>, secs: &str) -> String {
    match code {
        Some(EXIT_DEADLINE) => format!("was killed at its {secs}s deadline"),
        Some(EXIT_NOT_FOUND) => "program not found (exit 127)".to_string(),
        Some(EXIT_NOT_EXECUTABLE) => "program not executable (exit 126)".to_string(),
        Some(n) if n > 128 => format!("was killed by signal {}", n - 128),
        Some(n) => format!("exited {n} with no message"),
        None => "ended with no exit status".to_string(),
    }
}

// Exception to law-a-unit-test-calls-no-binary: spawning a process is the code under test.
#[cfg(test)]
mod tests;
