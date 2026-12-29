//! The one door for every change Spira makes outside itself: a push, a GitHub write, a wiki push.
//! Nothing gets longer than [`LIMIT`], and with a lease nothing runs that lc-serve has not just
//! let through. Shell reaches it as `spira-config outside`.

use std::ffi::OsStr;
use std::io::{self, BufRead, Read, Write};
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

/// How long the door waits for lc-serve, which asks S3 before it answers.
// batch-job: past the ten seconds lc-serve gives a lease verb.
const ASK_WAIT: Duration = Duration::from_secs(12);

/// Asks lc-serve, which holds the lease, to let a change outside through. No answer is no.
fn admit(what: &str) -> io::Result<()> {
    let cfg = crate::process::cfg;
    // A config that is named and cannot be read is not an empty lease_url. With none named there
    // is no installation to hold one.
    let url = match cfg("SPIRA_LEASE_URL") {
        Ok(url) => url,
        Err(_) if std::env::var_os("SPIRA_TOML").is_none() => return Ok(()),
        Err(why) => {
            return Err(io::Error::other(format!(
                "outside change not made, lease_url is unreadable: {why}"
            )))
        }
    };
    if url.is_empty() {
        return Ok(());
    }
    let what = crate::redact::redact_line(&what.replace('\n', " "))
        .chars()
        .take(200)
        .collect::<String>();
    cfg("SPIRA_LC_SOCKET")
        .and_then(|socket| ask(&socket, &what).map_err(|e| format!("lc-serve at {socket}: {e}")))
        .map_err(|why| {
            io::Error::other(format!(
                "outside change not made, the active-installation lease does not allow it: {why}"
            ))
        })
}

fn ask(socket: &str, what: &str) -> Result<(), String> {
    let io = |e: io::Error| e.to_string();
    let mut stream = UnixStream::connect(socket).map_err(io)?;
    stream.set_write_timeout(Some(ASK_WAIT)).map_err(io)?;
    stream.set_read_timeout(Some(ASK_WAIT)).map_err(io)?;
    let request = serde_json::json!(["lease", "outside", what]);
    writeln!(stream, "{request}").map_err(io)?;
    let mut answer = io::BufReader::new(stream);
    let mut head = String::new();
    answer.read_line(&mut head).map_err(io)?;
    let head: serde_json::Value =
        serde_json::from_str(&head).map_err(|_| "closed with no answer".to_string())?;
    if head["exit_code"].as_i64() == Some(0) {
        return Ok(());
    }
    let mut said = String::new();
    let _ = answer.read_to_string(&mut said);
    Err(said.trim().to_string())
}

/// A change its caller runs itself (an HTTP request, a `Proc` port): `run` must end it, and
/// whatever it started, within the time it is handed.
pub fn within<T>(what: &str, asked: Duration, run: impl FnOnce(Duration) -> T) -> io::Result<T> {
    admit(what)?;
    Ok(run(limit(asked)))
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

    fn admit(&self) -> io::Result<()> {
        let words: Vec<_> = std::iter::once(self.cmd.get_program())
            .chain(self.cmd.get_args())
            .map(OsStr::to_string_lossy)
            .collect();
        admit(&words.join(" "))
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
        self.admit()?;
        let out = self.cmd.output()?;
        Ok(self.named(out))
    }

    /// [`Change::output`] with `input` on stdin.
    pub fn output_fed(&mut self, input: &[u8]) -> io::Result<Output> {
        self.cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        self.admit()?;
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
        self.admit()?;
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
        assert_eq!(within("x", Duration::ZERO, |l| l).unwrap(), LIMIT);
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
    fn with_a_lease_a_change_runs_only_when_lc_serve_says_yes() {
        let dir = testkit::TempDir::new("outside-lease");
        let socket = dir.path().join("sock");
        let toml = crate::process::fixture_toml(
            dir.path(),
            &[
                ("SPIRA_LEASE_URL", "s3://b/lease/active.json"),
                ("SPIRA_LC_SOCKET", socket.to_str().unwrap()),
            ],
        );
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let made = dir.path().join("made");
        let touch = || crate::process::with_fresh(|| change("touch").arg(&made).status()).unwrap();

        let down = touch().unwrap_err().to_string();
        assert!(down.contains("lc-serve at"), "{down}");
        assert!(!made.exists(), "a down lc-serve is a no");

        let serve = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let heard = std::thread::spawn(move || {
            [
                "{\"exit_code\":1,\"len\":13}\nrefused: held",
                "{\"exit_code\":0,\"len\":0}\n",
            ]
            .map(|reply| {
                let (mut got, mut line) = (serve.accept().unwrap().0, String::new());
                io::BufReader::new(got.try_clone().unwrap())
                    .read_line(&mut line)
                    .unwrap();
                got.write_all(reply.as_bytes()).unwrap();
                line
            })
        });
        let refused = touch().unwrap_err().to_string();
        assert!(refused.ends_with("refused: held"), "{refused}");
        assert!(!made.exists(), "a no is a no");
        assert!(touch().unwrap().success());
        assert!(made.exists());
        let asked = heard.join().unwrap();
        assert!(
            asked[0].starts_with("[\"lease\",\"outside\",\"touch "),
            "{}",
            asked[0]
        );
    }

    #[test_id(tu7m3qa)]
    #[test]
    fn a_lease_that_cannot_be_read_is_not_an_empty_one() {
        let dir = testkit::TempDir::new("outside-unread");
        let toml = dir.path().join("spira.toml");
        std::fs::write(&toml, "not toml [").unwrap();
        let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
        let made = dir.path().join("made");
        let run = crate::process::with_fresh(|| change("touch").arg(&made).status()).unwrap();
        let said = run.unwrap_err().to_string();
        assert!(said.contains("unreadable"), "{said}");
        assert!(!made.exists());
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
