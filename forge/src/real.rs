//! Production `Gh`/`Proc`: exec `timeout $GH_TIMEOUT $SPIRA_GH <args...>`, exactly the two
//! processes bash's `ghq()` launched (`timeout "${GH_TIMEOUT:-120}" "${SPIRA_GH:-gh}" "$@"`).
//! The credential path is whatever `$SPIRA_GH` is — this never reads a token itself.

use crate::ports::{Gh, GhOut, Proc};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

pub struct RealGh;

/// `GH_TIMEOUT` is not a registered `spira/conf.d` key — the per-invocation timeout
/// override every `timeout` call here takes, read straight off the environment.
fn gh_timeout() -> String {
    std::env::var("GH_TIMEOUT")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "120".into())
}

/// `SPIRA_GH`, a registered config key (spira/conf.d) — the one source of config, through
/// `spira_config::process::cfg`, never a competing environment override (per Ryan
/// 2026-10-05). Its own declared default is the empty string, and empty IS the configured
/// meaning "use the system gh" (spira/conf.d/SPIRA_GH's own DOC) — not a Rust-side
/// fallback this crate invents, so substituting `"gh"` for an empty *declared* value stays.
fn spira_gh() -> Result<String, String> {
    let v = spira_config::process::cfg("SPIRA_GH")?;
    Ok(if v.is_empty() { "gh".to_string() } else { v })
}

fn run(repo: Option<&Path>, args: &[&str], input: Option<&[u8]>, merge_stderr: bool) -> GhOut {
    match spira_gh() {
        Ok(gh) => run_as(&gh, repo, args, input, merge_stderr),
        Err(e) => {
            warn!("forge: {e}");
            GhOut {
                code: -1,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    }
}

fn run_as(
    gh: &str,
    repo: Option<&Path>,
    args: &[&str],
    input: Option<&[u8]>,
    merge_stderr: bool,
) -> GhOut {
    // EXTERNAL: gh, under timeout
    let mut c = Command::new("timeout");
    c.arg(gh_timeout()).arg(gh).args(args);
    if let Some(r) = repo {
        c.current_dir(r);
    }
    c.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    c.stdout(Stdio::piped());
    c.stderr(Stdio::piped());
    spira_config::bounded::count_start(c.get_program());
    spira_config::bounded::count_start(gh.as_ref());
    #[allow(
        clippy::disallowed_methods,
        reason = "the gh runner counts both timeout and gh itself, above"
    )]
    let mut child = match c.spawn() {
        Ok(c) => c,
        Err(_) => {
            return GhOut {
                code: -1,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    };
    if let Some(bytes) = input {
        if let Some(mut si) = child.stdin.take() {
            let _ = si.write_all(bytes);
        }
    }
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(_) => {
            return GhOut {
                code: -1,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        }
    };
    answer(out, merge_stderr)
}

fn answer(out: std::process::Output, merge_stderr: bool) -> GhOut {
    let mut stdout = out.stdout;
    if merge_stderr {
        stdout.extend_from_slice(&out.stderr);
    }
    GhOut {
        code: out.status.code().unwrap_or(-1),
        stdout,
        stderr: if merge_stderr { Vec::new() } else { out.stderr },
    }
}

/// A write, through the door: never past its limit, whatever `GH_TIMEOUT` says.
fn write(repo: Option<&Path>, args: &[&str], input: Option<&[u8]>, merge_stderr: bool) -> GhOut {
    match spira_gh() {
        Ok(gh) => write_as(&gh, &gh_timeout(), repo, args, input, merge_stderr),
        Err(e) => {
            warn!("forge: {e}");
            unrun()
        }
    }
}

fn unrun() -> GhOut {
    GhOut {
        code: -1,
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

fn write_as(
    gh: &str,
    timeout: &str,
    repo: Option<&Path>,
    args: &[&str],
    input: Option<&[u8]>,
    merge_stderr: bool,
) -> GhOut {
    let limit = spira_config::outside::limit_named(timeout);
    let mut c = spira_config::outside::change_within(gh, limit);
    c.args(args);
    if let Some(r) = repo {
        c.current_dir(r);
    }
    let ran = match input {
        Some(bytes) => c.output_fed(bytes),
        None => c.output(),
    };
    ran.map_or_else(|_| unrun(), |out| answer(out, merge_stderr))
}

impl Gh for RealGh {
    fn call(&self, repo: Option<&Path>, args: &[&str]) -> GhOut {
        counted(args, run(repo, args, None, false))
    }
    fn call_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut {
        counted(args, run(repo, args, input, true))
    }
    fn change(&self, repo: Option<&Path>, args: &[&str]) -> GhOut {
        counted(args, write(repo, args, None, false))
    }
    fn change_merged(&self, repo: Option<&Path>, args: &[&str], input: Option<&[u8]>) -> GhOut {
        counted(args, write(repo, args, input, true))
    }
}

fn counted(args: &[&str], out: GhOut) -> GhOut {
    crate::spend::note(args, out.code);
    out
}

pub struct RealProc;

impl Proc for RealProc {
    fn run(&self, program: &str, args: &[&str], input: Option<&[u8]>) -> (i32, Vec<u8>) {
        let envs = match spira_config::release_env::child_path_env_for_process() {
            Ok(e) => e,
            Err(e) => return (2, format!("forge: {e}").into_bytes()),
        };
        // EXTERNAL: python3 (the artifact-zip reader) and gh api
        let mut c = spira_config::bounded::bounded(program);
        c.envs(envs);
        c.args(args);
        c.stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        c.stdout(Stdio::piped());
        c.stderr(Stdio::null());
        let mut child = match c.spawn() {
            Ok(c) => c,
            Err(_) => return (-1, Vec::new()),
        };
        if let Some(bytes) = input {
            if let Some(mut si) = child.stdin.take() {
                let _ = si.write_all(bytes);
            }
        }
        match child.wait_with_output() {
            Ok(o) => (o.status.code().unwrap_or(-1), o.stdout),
            Err(_) => (-1, Vec::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    // Exception to law-a-unit-test-calls-no-binary: the real spawn path is what it measures.
    #[test_id(td975zr)]
    #[test]
    fn a_gh_write_past_its_limit_is_killed_and_says_so() {
        let out = write_as("sleep", "0.2", None, &["30"], None, true);
        assert_eq!(out.code, spira_config::bounded::EXIT_DEADLINE);
        assert!(
            out.text().contains("was killed at its 0.2s deadline"),
            "{}",
            out.text()
        );
    }

    #[test_id(tgdec8d)]
    #[test]
    fn a_gh_call_counts_timeout_and_the_gh_it_runs_in_the_threads_tally() {
        let (out, got) =
            spira_config::bounded::counting(|| run_as("true", None, &["x"], None, false));
        assert_eq!(out.code, 0);
        assert_eq!(
            got,
            std::collections::BTreeMap::from([("timeout".to_string(), 1), ("true".to_string(), 1)])
        );
    }
}
