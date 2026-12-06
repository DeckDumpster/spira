//! What a real nextest run holds for a test its slow timeout killed: the fixtures and the
//! assertions shared by the round's and the gate's tests of `tools/test-sandbox/stall-capture`.

use std::path::{Path, PathBuf};

pub const BLOCKED_FN: &str = "blocked_on_a_pipe_nobody_writes";

/// A unit test blocked in `BLOCKED_FN`, reading a pipe whose write end this process holds.
pub const HUNG_LIB: &str = "#[cfg(test)]\nmod t {\n    use std::io::Read;\n    #[inline(never)]\n    fn blocked_on_a_pipe_nobody_writes() {\n        let (mut r, _w) = std::io::pipe().unwrap();\n        let _ = r.read(&mut [0u8; 1]);\n    }\n    #[test]\n    fn hangs() { blocked_on_a_pipe_nobody_writes(); }\n}\n";

/// The built wrapper, beside the running test executable; the calling crate declares `spira-config` in its `test-bins`.
fn built() -> PathBuf {
    crate::built_beside(&crate::manifest_dir(), &std::env::current_exe().expect("current_exe"), "stall-capture")
}

/// Where the nextest config looks for the wrapper in a crate at `dir` built under `profile_dir`.
fn installed(dir: &Path, profile_dir: &str) -> PathBuf {
    dir.join("target").join(profile_dir).join("stall-capture")
}

/// Puts the built wrapper where a nextest config relative to the target of the crate at `dir`
/// finds it.
pub fn install_wrapper(dir: &Path, profile_dir: &str) {
    let to = installed(dir, profile_dir);
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(built(), to).unwrap();
}

/// Replaces the installed wrapper with a launcher that runs it with no PATH, so the backtrace
/// program cannot be found whatever the host carries.
pub fn hide_backtrace_program(dir: &Path, profile_dir: &str) {
    let to = installed(dir, profile_dir);
    std::fs::remove_file(&to).unwrap();
    crate::write_exe(&to, &format!("#!/bin/sh\nPATH=/nonexistent exec {} \"$@\"\n", built().display()));
}

/// The block under `test`'s `TIMEOUT` line in a nextest log: up to the next status line.
pub fn timeout_block<'a>(log: &'a str, test: &str) -> Option<(f64, &'a str)> {
    let at = log.lines().position(|l| l.trim_start().starts_with("TIMEOUT") && l.contains(test))?;
    let rest: Vec<&str> = log.lines().skip(at).collect();
    let secs = rest[0].split('[').nth(1)?.split('s').next()?.trim().parse().ok()?;
    let end = rest.iter().skip(1).position(|l| l.split_whitespace().next().is_some_and(|w| w.chars().all(|c| c.is_ascii_uppercase() || c == '-') && w.len() > 3 && l.contains('['))).map_or(rest.len(), |p| p + 1);
    let start = log.lines().take(at).map(|l| l.len() + 1).sum::<usize>();
    let len = rest[..end].iter().map(|l| l.len() + 1).sum::<usize>();
    Some((secs, &log[start..(start + len).min(log.len())]))
}

/// Panics unless `test`'s `TIMEOUT` block carries every part of the capture, each line saying
/// what it read or why it could not, and the kill came within `within_secs`.
pub fn assert_capture(log: &str, test: &str, within_secs: f64) {
    let (secs, block) = timeout_block(log, test).unwrap_or_else(|| panic!("no TIMEOUT line for {test}: {log}"));
    assert!(secs < within_secs, "killed after {secs}s, wanted under {within_secs}s: {log}");
    for want in ["stall-capture: wchan: thread ", "stall-capture: kernel stack: ", "stall-capture: io: rchar: ", "stall-capture: io: wchar: ", "stall-capture: pressure io: some ", "stall-capture: pressure cpu: some "] {
        assert!(block.contains(want), "the TIMEOUT block lacks {want:?}: {log}");
    }
    assert!(!block.contains("wchan: unreadable"), "wchan unreadable: {log}");
    let named = block.lines().any(|l| l.contains("stall-capture: backtrace: ") && l.contains(BLOCKED_FN));
    let says_absent = block.lines().any(|l| l.contains("stall-capture: backtrace: unavailable: eu-stack is not on PATH"));
    assert!(named || (says_absent && !on_path("eu-stack")), "no backtrace names {BLOCKED_FN}: {log}");
}


/// Whether `program` is in a directory of this process's PATH: a host without the pinned
/// environment's backtrace program is told so by the capture, which is then the right answer.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(program).is_file()))
}
