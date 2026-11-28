use ports::{drain, Drain, Keep};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub enum Ran {
    Out { stdout: String, stderr: String },
    Missing,
    Timeout,
}

const DRAIN_GRACE: Duration = Duration::from_millis(250);

/// A stream's whole output, or nothing if something still holds its pipe after the grace.
fn output(d: &Drain) -> String {
    if d.wait_closed(Instant::now() + DRAIN_GRACE) {
        String::from_utf8_lossy(&d.take()).into_owned()
    } else {
        String::new()
    }
}

/// Runs `argv` in its own process group, killing the group when `budget` lapses.
pub fn run(argv: &[String], cwd: &Path, budget: Duration) -> Ran {
    let Some((prog, args)) = argv.split_first() else { return Ran::Missing };
    let mut cmd = Command::new(prog);
    cmd.args(args).current_dir(cwd).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let Ok(mut child) = cmd.spawn() else { return Ran::Missing };
    let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let drains = drain("habit-stdout", stdout, Keep::All).and_then(|o| Ok((o, drain("habit-stderr", stderr, Keep::All)?)));
    let Ok((out, err)) = drains else {
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
        return Ran::Missing;
    };
    let deadline = Instant::now() + budget;
    let timed_out = loop {
        match child.try_wait() {
            Ok(Some(_)) => break false,
            Ok(None) if Instant::now() >= deadline => {
                unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                let _ = child.wait();
                break true;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => break true,
        }
    };
    let (stdout, stderr) = (output(&out), output(&err));
    if timed_out {
        Ran::Timeout
    } else {
        Ran::Out { stdout, stderr }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test_id(tno75vz)]
    #[test]
    fn a_stream_still_held_open_after_the_grace_reads_as_empty() {
        let (r, mut w) = std::io::pipe().unwrap();
        w.write_all(b"partial finding").unwrap();
        assert_eq!(output(&drain("t-held", r, Keep::All).unwrap()), "");
    }
}
