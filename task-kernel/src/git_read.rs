//! Git read through the processes the harness launches, each under a deadline.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ports::Keep;
use spira_config::bounded::Counted as _;

const GIT_DEADLINE: Duration = Duration::from_secs(4);

/// Runs git in `dir`; the exit code and stdout, or an error when git could not start or outlived
/// `GIT_DEADLINE`. Stdout is drained while git runs so a large listing cannot fill the pipe and
/// stall it into the deadline.
pub fn git(dir: &Path, args: &[&str]) -> Result<(Option<i32>, Vec<u8>), String> {
    let cmd = reading(Path::new("git"), dir, args);
    bounded(cmd, GIT_DEADLINE).map(|(code, out, _)| (code, out))
}

/// Runs git in `dir` and returns stdout on exit 0; otherwise the cause in git's own words: the
/// exit code with its stderr, death by signal with its stderr, or the spawn or timeout error.
pub fn git_ok(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    git_ok_with(Path::new("git"), dir, args)
}

/// [`git_ok`] through the git program `program`.
pub fn git_ok_with(program: &Path, dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    ok_or_cause(reading(program, dir, args), GIT_DEADLINE)
}

/// For reads only. No optional lock: the deadline's SIGKILL would leave `index.lock` behind.
fn reading(program: &Path, dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(program);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-C")
        .arg(dir)
        .args(args);
    cmd
}

fn ok_or_cause(cmd: Command, deadline: Duration) -> Result<Vec<u8>, String> {
    match bounded(cmd, deadline)? {
        (Some(0), out, _) => Ok(out),
        (Some(code), _, err) => Err(format!(
            "exit {code}: {}",
            String::from_utf8_lossy(&err).trim()
        )),
        (None, _, err) => Err(format!(
            "killed by signal: {}",
            String::from_utf8_lossy(&err).trim()
        )),
    }
}

/// Exit code (none when killed by a signal), stdout, stderr.
type Ran = (Option<i32>, Vec<u8>, Vec<u8>);

trait Running {
    /// Outer `None` while running; inner the exit code, `None` for a signal.
    fn try_wait(&mut self) -> std::io::Result<Option<Option<i32>>>;
    fn kill_and_reap(&mut self);
}

impl Running for std::process::Child {
    fn try_wait(&mut self) -> std::io::Result<Option<Option<i32>>> {
        std::process::Child::try_wait(self).map(|s| s.map(|s| s.code()))
    }
    fn kill_and_reap(&mut self) {
        let _ = self.kill();
        let _ = self.wait();
    }
}

pub fn bounded(mut cmd: Command, deadline: Duration) -> Result<Ran, String> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .counted()
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    let out = child.stdout.take().ok_or("no stdout pipe")?;
    let err = child.stderr.take().ok_or("no stderr pipe")?;
    collect(child, out, err, deadline)
}

fn collect<C: Running>(
    mut child: C,
    out: impl Read + Send + 'static,
    err: impl Read + Send + 'static,
    deadline: Duration,
) -> Result<Ran, String> {
    let drains = ports::drain("git-read-stdout", out, Keep::All)
        .and_then(|o| Ok((o, ports::drain("git-read-stderr", err, Keep::All)?)));
    let (out, err) = match drains {
        Ok(d) => d,
        Err(e) => {
            child.kill_and_reap();
            return Err(format!("output reader: {e}"));
        }
    };
    let started = Instant::now();
    let code = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(code) => break code,
            None if started.elapsed() >= deadline => {
                child.kill_and_reap();
                return Err(format!(
                    "timed out after {} ms (deadline {deadline:?})",
                    started.elapsed().as_millis()
                ));
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    Ok((code, out.join(), err.join()))
}
