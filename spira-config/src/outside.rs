//! The one door for every change Spira makes outside itself: a push, a GitHub write, a wiki push.
//! Nothing gets longer than [`LIMIT`]. Shell reaches it as `spira-config outside`.

use std::ffi::OsStr;
use std::io::{self, BufRead, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{ExitStatus, Output, Stdio};
use std::time::Duration;

use crate::bounded::{bounded_for, how_it_ended, Bounded, EXIT_DEADLINE};

pub const LIMIT: Duration = Duration::from_secs(60);

/// What a change asking for `asked` gets; asking for none gets [`LIMIT`], not forever.
pub fn limit(asked: Duration) -> Duration {
    match asked.is_zero() {
        true => LIMIT,
        false => asked.min(LIMIT),
    }
}

/// [`limit`] of a `timeout`-style duration (`GH_TIMEOUT`); unreadable gets [`LIMIT`].
pub fn limit_named(asked: &str) -> Duration {
    let (number, unit) = match asked.char_indices().last() {
        Some((i, 's')) => (&asked[..i], 1.0),
        Some((i, 'm')) => (&asked[..i], 60.0),
        Some((i, 'h')) => (&asked[..i], 3600.0),
        Some((i, 'd')) => (&asked[..i], 86400.0),
        _ => (asked, 1.0),
    };
    number
        .parse::<f64>()
        .ok()
        .and_then(|n| Duration::try_from_secs_f64(n * unit).ok())
        .map_or(LIMIT, limit)
}

/// How long the door waits for lc-serve to take note; it answers before it asks S3.
const NOTE_WAIT: Duration = Duration::from_millis(500);

/// Tells lc-serve, which holds the lease, of a change about to be made outside. It only
/// watches: nothing here stops or fails the change. Without lc-serve the lease's answer is no,
/// and nobody else is there to log it.
fn announce(what: &str) {
    let cfg = crate::process::cfg;
    if !cfg("SPIRA_LEASE_URL").is_ok_and(|u| !u.is_empty()) {
        return;
    }
    let what = crate::redact::redact_line(&what.replace('\n', " "))
        .chars()
        .take(200)
        .collect::<String>();
    let Err(why) = cfg("SPIRA_LC_SOCKET").and_then(|socket| tell(&socket, &what)) else {
        return;
    };
    let at = crate::vtime::now_epoch();
    let line = format!("t={at} would refuse outside change: {what}: lc-serve is down ({why})\n");
    let kept = cfg("SPIRA_RUN").and_then(|run| {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(Path::new(&run).join("lease.log"))
            .and_then(|mut f| f.write_all(line.as_bytes()))
            .map_err(|e| e.to_string())
    });
    if let Err(e) = kept {
        eprintln!("lease.log is not written ({e}): {line}");
    }
}

fn tell(socket: &str, what: &str) -> Result<(), String> {
    let io = |e: io::Error| format!("{socket}: {e}");
    let mut stream = UnixStream::connect(socket).map_err(io)?;
    stream.set_write_timeout(Some(NOTE_WAIT)).map_err(io)?;
    stream.set_read_timeout(Some(NOTE_WAIT)).map_err(io)?;
    let request = serde_json::json!(["lease", "outside", what]);
    writeln!(stream, "{request}").map_err(io)?;
    let mut answer = String::new();
    io::BufReader::new(stream)
        .read_line(&mut answer)
        .map_err(io)?;
    match answer.is_empty() {
        true => Err(format!("{socket}: closed with no answer")),
        false => Ok(()),
    }
}

/// A change its caller runs itself (an HTTP request, a `Proc` port): `run` must end it, and
/// whatever it started, within the time it is handed.
pub fn within<T>(what: &str, asked: Duration, run: impl FnOnce(Duration) -> T) -> T {
    announce(what);
    run(limit(asked))
}

/// A command that changes something outside Spira.
pub fn change(program: impl AsRef<OsStr>) -> Change {
    change_within(program, LIMIT)
}

/// [`change`] for a caller with a shorter limit of its own.
pub fn change_within(program: impl AsRef<OsStr>, asked: Duration) -> Change {
    let limit = limit(asked);
    let mut cmd = bounded_for(&program, &limit.as_secs_f64().to_string());
    cmd.join_group();
    // SAFETY: both calls are async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            spira_provider_sdk::host::cloexec_above_stderr();
            // The watchdog lives in this process: a change must not outlive it unbounded.
            #[cfg(target_os = "linux")]
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }
    Change { cmd, limit }
}

pub struct Change {
    cmd: Bounded,
    limit: Duration,
}

impl Change {
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.cmd.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.cmd.args(args);
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.cmd.current_dir(dir);
        self
    }

    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.cmd.stdin(cfg);
        self
    }

    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.cmd.stdout(cfg);
        self
    }

    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.cmd.stderr(cfg);
        self
    }

    /// A shorter limit than the one it was built with; never a longer one.
    pub fn at_most(&mut self, asked: Duration) -> &mut Self {
        self.limit = limit(asked).min(self.limit);
        self.cmd.deadline(self.limit);
        self
    }

    pub fn get_args(&self) -> std::process::CommandArgs<'_> {
        self.cmd.get_args()
    }

    fn announce(&self) {
        let words: Vec<_> = std::iter::once(self.cmd.get_program())
            .chain(self.cmd.get_args())
            .map(OsStr::to_string_lossy)
            .collect();
        announce(&words.join(" "));
    }

    fn timed_out(&self, status: ExitStatus) -> Option<String> {
        (status.code() == Some(EXIT_DEADLINE)).then(|| {
            format!(
                "{} {}",
                self.cmd.get_program().to_string_lossy(),
                how_it_ended(status.code(), &self.limit.as_secs_f64().to_string())
            )
        })
    }

    /// A timeout is exit 124, and its stderr ends by saying so.
    pub fn output(&mut self) -> io::Result<Output> {
        self.announce();
        let out = self.cmd.output()?;
        Ok(self.named(out))
    }

    /// [`Change::output`] with `input` on stdin.
    pub fn output_fed(&mut self, input: &[u8]) -> io::Result<Output> {
        self.cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.announce();
        let mut child = self.cmd.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            // A program that answers without reading closes the pipe; its status says so.
            let _ = stdin.write_all(input);
        }
        Ok(self.named(child.wait_with_output()?))
    }

    fn named(&self, mut out: Output) -> Output {
        if let Some(said) = self.timed_out(out.status) {
            if !out.stderr.is_empty() && !out.stderr.ends_with(b"\n") {
                out.stderr.push(b'\n');
            }
            out.stderr.extend_from_slice(said.as_bytes());
        }
        out
    }

    /// A timeout is exit 124, said on this process's stderr whatever the child's was.
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.announce();
        let status = self.cmd.status()?;
        if let Some(said) = self.timed_out(status) {
            eprintln!("{said}");
        }
        Ok(status)
    }
}

// Exception to law-a-unit-test-calls-no-binary: spawning a process is the code under test.
#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t6h24v0)]
    #[test]
    fn no_asking_lifts_a_change_above_the_limit() {
        for asked in ["120", "2m", "1h", "0", "", "soon", "-1"] {
            assert_eq!(limit_named(asked), LIMIT, "{asked:?}");
        }
        assert_eq!(limit_named("30"), Duration::from_secs(30));
        assert_eq!(limit_named("0.5s"), Duration::from_millis(500));
        assert_eq!(limit(Duration::from_secs(600)), LIMIT);
        assert_eq!(within("x", Duration::ZERO, |l| l), LIMIT);
    }

    #[test_id(tcub2am)]
    #[test]
    fn a_change_past_its_limit_is_killed_with_its_children_and_says_so() {
        let dir = testkit::TempDir::new("outside-limit");
        let left = dir.path().join("left");
        // The child's child holds none of our pipes: `output` would wait for one that survived.
        let script = "sleep 300 >/dev/null 2>&1 & echo $! >\"$1\"; wait";
        // A loaded host can reach a short limit before the shell has started its child.
        let (out, limit, child) = ["0.1", "1", "5"]
            .into_iter()
            .find_map(|limit| {
                let out = change_within("sh", limit_named(limit))
                    .args(["-c", script, "sh"])
                    .arg(&left)
                    .output()
                    .unwrap();
                let child = std::fs::read_to_string(&left).ok()?;
                Some((out, limit, child.trim().parse::<u32>().ok()?))
            })
            .expect("the shell never started its child");
        assert_eq!(out.status.code(), Some(EXIT_DEADLINE));
        let said = String::from_utf8_lossy(&out.stderr);
        let want = format!("was killed at its {limit}s deadline");
        assert!(said.contains(&want), "{said}");
        assert!(testkit::gone(child), "the child's child outlived the limit");
    }

    #[test_id(tl3as7d)]
    #[test]
    fn with_a_lease_a_change_is_told_to_lc_serve_and_logged_here_when_it_is_down() {
        let dir = testkit::TempDir::new("outside-lease");
        let socket = dir.path().join("sock");
        let run = dir.path().display().to_string();
        let toml = crate::process::fixture_toml(
            dir.path(),
            &[
                ("SPIRA_LEASE_URL", "s3://b/lease/active.json"),
                ("SPIRA_LC_SOCKET", socket.to_str().unwrap()),
                ("SPIRA_RUN", &run),
            ],
        );
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let log = dir.path().join("lease.log");
        let say =
            || crate::process::with_fresh(|| change("true").args(["push", "-q"]).status()).unwrap();

        assert!(say().unwrap().success(), "a down lc-serve stops nothing");
        let said = std::fs::read_to_string(&log).unwrap();
        assert!(
            said.contains("would refuse outside change: true push -q"),
            "{said}"
        );

        std::fs::remove_file(&log).unwrap();
        let serve = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let heard = std::thread::spawn(move || {
            let (mut got, mut line) = (serve.accept().unwrap().0, String::new());
            io::BufReader::new(got.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            got.write_all(b"{}\n").unwrap();
            line
        });
        assert!(say().unwrap().success());
        assert_eq!(
            heard.join().unwrap(),
            "[\"lease\",\"outside\",\"true push -q\"]\n"
        );
        assert!(!log.exists(), "lc-serve logs what it is told of");
    }

    #[test_id(tcd34py)]
    #[test]
    fn a_change_that_ends_in_time_is_its_own_answer() {
        let out = change("sh")
            .args(["-c", "cat; echo no >&2; exit 3"])
            .output_fed(b"body")
            .unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(out.stdout, b"body");
        assert_eq!(out.stderr, b"no\n");
    }
}
