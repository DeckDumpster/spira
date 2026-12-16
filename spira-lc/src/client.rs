//! The CLI's socket client: every store call goes to the one service that owns the store's
//! connections (`lc-serve`, or the system-user `spira-lc.service`), which keeps them open and
//! commits concurrent writes together (sp-yvyvzd). Never used for `serve` itself or for the
//! admin verbs, which need their own explicit credentials (root, typically) rather than
//! whatever the daemon happens to hold, nor for `classify` (see [`try_socket`]).
//!
//! NO SILENT FALLBACK (sp-yvyvzd; law-a-fallback-has-a-forced-mode,
//! law-a-config-value-has-no-fallback). A declared socket that does not answer is the service
//! being down, and the call fails naming it: a per-call direct connection behind it hid the
//! outage and was the connection churn on :3307. Direct mode is a declared choice, never a
//! fallback: `spira.lc_socket = ""` (test fixtures, which run no service).

use spira_store::lc_call::{Fail, Reply};
use std::time::Duration;

/// law-calls-have-deadlines: a client waits at most 5 s; the service stops at 3 s.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(5);
/// By when a call not yet answered has said why on stderr: short of the 5 s a caller bounds
/// this process by, or it is killed having said nothing.
const NOT_RUNNING_WAIT: Duration = Duration::from_secs(4);
/// The repair sweeps, which the service bounds at the query deadline, not 3 s.
// batch-job: a sweep, bounded by the service's query deadline plus the reply.
const BATCH_TIMEOUT: Duration = Duration::from_secs(12);

/// Where a store call goes, from the one declared `spira.lc_socket`.
#[derive(Debug, PartialEq)]
pub enum Route {
    /// Through the service on this socket; nothing else.
    Service(String),
    /// Declared empty: this process opens its own connection (fixtures with no service).
    Direct,
}

/// The declared route; `Err` names the config failure, which is never read as "direct".
pub fn route() -> Result<Route, String> {
    route_of(spira_config::process::cfg("SPIRA_LC_SOCKET"))
}

fn route_of(declared: Result<String, String>) -> Result<Route, String> {
    match declared {
        Ok(p) if p.trim().is_empty() => Ok(Route::Direct),
        Ok(p) => Ok(Route::Service(p)),
        Err(e) => Err(format!(
            "cannot tell: the lifecycle service socket (spira.lc_socket) does not resolve: {e}"
        )),
    }
}

/// The submit steps read Git in the caller's checkout, which the service cannot; the store calls
/// they make are each routed on their own.
const SUBMIT_STEPS: &[&str] = &["submit-prepare", "submit-apply"];

/// `None`: run this verb in-process (it is never forwarded, or direct mode is declared).
/// Otherwise the service's answer, or exit 2 naming the service when it does not answer.
pub fn try_socket(args: &[String]) -> Option<(i32, String)> {
    // The admin verbs run with the caller's own credentials and environment, never the service's.
    if matches!(
        args.first().map(|s| s.as_str()),
        Some("serve")
            | Some("admin-create-store")
            | Some("admin-store")
            | Some("admin-close-root")
            | Some("admin-provision-reader")
            | Some("admin-provision-writer")
            | Some("admin-ensure-indexes")
    ) {
        return None;
    }
    // One source of config (per Ryan 2026-10-05): $SPIRA_TOML's declared socket path, never
    // this process's own environment.
    route_call(args, route())
}

fn route_call(args: &[String], routed: Result<Route, String>) -> Option<(i32, String)> {
    let here = args
        .first()
        .is_some_and(|v| SUBMIT_STEPS.contains(&v.as_str()));
    let socket_path = match routed {
        Ok(Route::Direct) => return None,
        Ok(Route::Service(_)) if here => return None,
        Ok(Route::Service(p)) => p,
        Err(e) => return Some((2, e)),
    };
    Some(forward(&socket_path, args))
}

/// One request to the service on `socket_path`.
pub(crate) fn forward(socket_path: &str, args: &[String]) -> (i32, String) {
    let (code, out, err) = served(socket_path, args, None);
    (code, format!("{out}{err}"))
}

/// One request with `stdin` as its body; the answer's stdout and stderr apart.
pub(crate) fn forward_with(
    socket_path: &str,
    args: &[String],
    stdin: Option<&str>,
) -> (i32, String, String) {
    let batch = args.first().is_some_and(|v| {
        crate::composed::SWEEPS.contains(&v.as_str())
            || spira_store::lc_call::READER_VERBS.contains(&v.as_str())
    });
    let limit = if batch { BATCH_TIMEOUT } else { TIMEOUT };
    forward_within(socket_path, args, stdin, limit, Duration::MAX)
}

pub(crate) fn forward_within(
    socket_path: &str,
    args: &[String],
    stdin: Option<&str>,
    limit: Duration,
    not_running_wait: Duration,
) -> (i32, String, String) {
    forward_observed(socket_path, args, stdin, limit, not_running_wait, |_| {})
}

/// [`forward_within`], telling `after_attempt` how each attempt on the socket ended.
pub(crate) fn forward_observed(
    socket_path: &str,
    args: &[String],
    stdin: Option<&str>,
    limit: Duration,
    not_running_wait: Duration,
    after_attempt: impl FnMut(&Result<Reply, Fail>),
) -> (i32, String, String) {
    forward_saying(
        socket_path,
        args,
        stdin,
        limit,
        not_running_wait,
        (NOT_RUNNING_WAIT, |line: String| eprintln!("{line}")),
        after_attempt,
    )
}

/// What a call not yet over has to say of itself.
#[derive(Default)]
struct SoFar {
    failed: Option<String>,
    request: Option<String>,
}

/// [`forward_observed`] giving `say` one line if the call is not over `after` it began: an attempt
/// still waiting says it too. A watch or a sweep is slow by design and says it only once it failed.
fn forward_saying(
    socket_path: &str,
    args: &[String],
    stdin: Option<&str>,
    limit: Duration,
    not_running_wait: Duration,
    (after, say): (Duration, impl FnOnce(String) + Send),
    mut after_attempt: impl FnMut(&Result<Reply, Fail>),
) -> (i32, String, String) {
    use spira_store::lc_call::{
        call_wait, connect_within, current_request_id, exchange_once, is_read, retrying_resent,
        CANNOT_TELL, DEADLINE,
    };
    let path = std::path::Path::new(socket_path);
    let so_far = std::sync::Mutex::new(SoFar::default());
    let lock = || {
        so_far
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    let (begun, first_attempt) = std::sync::mpsc::channel::<()>();
    let once = move |left| {
        lock().request = current_request_id().filter(|_| !is_read(args));
        let _ = begun.send(());
        let attempt =
            connect_within(path, left).and_then(|stream| exchange_once(stream, args, stdin));
        lock().failed = match &attempt {
            Err(
                Fail::NotRunning(m)
                | Fail::Dropped(m)
                | Fail::Final(m)
                | Fail::ContentUnreachable(m),
            ) => Some(m.clone()),
            Ok(r) => (r.code == CANNOT_TELL).then(|| r.text()),
        };
        after_attempt(&attempt);
        attempt
    };
    let answer = std::thread::scope(|scope| {
        let (over, waiting) = std::sync::mpsc::channel::<()>();
        scope.spawn(move || {
            if waiting.recv_timeout(after) != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                return;
            }
            if first_attempt.recv().is_err() {
                return;
            }
            let so_far = lock();
            if so_far.failed.is_none() && call_wait(args) != DEADLINE {
                return;
            }
            let verb = args
                .iter()
                .take(if args.first().is_some_and(|v| v == "content") {
                    2
                } else {
                    1
                })
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            let why = so_far
                .failed
                .as_deref()
                .unwrap_or("the attempt has not returned");
            let sent = so_far
                .request
                .as_ref()
                .map(|id| format!("; the write is under request {id}"))
                .unwrap_or_default();
            say(format!(
                "spira-lc: {verb}: not answered after {} ms, still trying: {why}{sent}",
                after.as_millis()
            ));
        });
        let answer = retrying_resent(args, path, limit, not_running_wait, once);
        drop(over);
        answer
    });
    match answer {
        Ok(r) => (r.code, r.out, r.err),
        Err(f) => (2, String::new(), f.into_text()),
    }
}

/// One attempt on `stream`. Once the request is on the wire the service may apply it whatever
/// happens to the reply, so a lost reply is "cannot tell" and never a fallback.
#[cfg(test)]
pub(crate) fn exchange(
    stream: std::os::unix::net::UnixStream,
    args: &[String],
    stdin: Option<&str>,
) -> (i32, String, String) {
    match spira_store::lc_call::exchange(
        Box::new(spira_store::lc_call::UnixPort::from(stream)),
        args,
        stdin,
    ) {
        Ok(r) => (r.code, r.out, r.err),
        Err(msg) => (2, msg, String::new()),
    }
}

/// A served verb's answer, awaited when the service recorded it: code, stdout, stderr.
pub(crate) fn served(
    socket_path: &str,
    argv: &[String],
    body: Option<&str>,
) -> (i32, String, String) {
    let (code, out, err) = forward_with(socket_path, argv, body);
    if spira_store::lc_call::parked_token(&out).is_some() {
        let reply = spira_store::lc_call::Reply {
            code,
            out,
            err,
            read_ended: false,
        };
        return match spira_store::lc_call::LcClient::socket(socket_path)
            .finish_parked(reply, argv, body)
        {
            Ok(r) => (r.code, r.out, r.err),
            Err(e) => (2, String::new(), format!("cannot tell: {e}\n")),
        };
    }
    match spira_store::lc_call::queued_id(&out) {
        Some(id) if code == 0 => match await_request(socket_path, id) {
            (code, why) if spira_store::lc_call::cannot_tell(code) => (code, String::new(), why),
            (code, out) => (code, out, err),
        },
        _ => (code, out, err),
    }
}

/// The answer of the recorded request `id`, polled until it is done. Every poll is a plain read.
pub fn await_request(socket_path: &str, id: &str) -> (i32, String) {
    match spira_store::lc_call::LcClient::socket(socket_path).await_record(id) {
        Ok(r) => (r.code, r.out),
        Err(e) => (2, format!("cannot tell: request {id}: {e}")),
    }
}

/// `f` with this thread's config read from a fixture declaring `declare`: a retried call reads it.
#[cfg(test)]
pub(crate) fn configured<T>(declare: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
    let dir = testkit::TempDir::new("lc-client-config");
    let toml = spira_config::process::fixture_toml(dir.path(), declare);
    let _env = testkit::env(&[(spira_config::process::TOML_ENV, toml.to_str())]);
    spira_config::process::with_fresh(f).expect("the fixture resolves")
}

#[cfg(test)]
mod tests {
    /// The admin verbs carry their own (superuser) credentials: forwarding one to the service
    /// would run it as the service user instead (see try_socket).
    #[test_id(twn8y1h)]
    #[test]
    fn admin_verbs_never_go_through_the_socket() {
        for verb in [
            "admin-create-store",
            "admin-store",
            "admin-close-root",
            "admin-provision-reader",
            "admin-provision-writer",
            "admin-ensure-indexes",
            "serve",
        ] {
            assert!(
                super::super::try_socket(&[verb.to_string(), "x".to_string()]).is_none(),
                "{verb}"
            );
        }
    }

    #[test_id(t4hsno0)]
    #[test]
    fn a_submit_step_runs_in_the_caller_unless_its_route_does_not_resolve() {
        use super::super::{route_call, Route};
        for verb in ["submit-prepare", "submit-apply"] {
            let args = [verb.to_string()];
            let served = Ok(Route::Service("lc.sock".into()));
            assert_eq!(route_call(&args, served), None, "{verb}");
            let unresolved = route_call(&args, Err("cannot tell: no route".into()));
            assert_eq!(
                unresolved,
                Some((2, "cannot tell: no route".into())),
                "{verb}"
            );
        }
    }

    #[test_id(tm42klz)]
    #[test]
    fn a_list_carrying_an_old_snapshot_flag_still_reaches_the_service() {
        let dir = testkit::TempDir::new("lc-client-flag");
        let path = dir.join("a-file").join("sock");
        std::fs::write(dir.join("a-file"), "").unwrap();
        let args: Vec<String> = ["list", "--live", "--snapshot"].map(String::from).to_vec();
        let (code, out) = super::super::route_call(
            &args,
            Ok(super::super::Route::Service(path.to_str().unwrap().into())),
        )
        .expect("a routed call is answered");
        assert_eq!(code, 2, "{out}");
        assert!(
            out.contains(path.to_str().unwrap()),
            "the call reached the socket: {out}"
        );
    }

    #[test_id(tlqu1im)]
    #[test]
    fn only_a_declared_empty_socket_means_direct_and_a_config_failure_is_never_direct() {
        use super::super::{route_of, Route};
        assert_eq!(route_of(Ok(String::new())), Ok(Route::Direct));
        assert_eq!(route_of(Ok("  ".into())), Ok(Route::Direct));
        assert_eq!(
            route_of(Ok("run/user/1000/spira-lc/sock".into())),
            Ok(Route::Service("run/user/1000/spira-lc/sock".into()))
        );
        let refused = route_of(Err("SPIRA_TOML is not set".into())).unwrap_err();
        assert!(
            refused.starts_with("cannot tell") && refused.contains("spira.lc_socket"),
            "{refused}"
        );
    }

    /// sp-yvyvzd: a declared socket nothing answers is the service down — exit 2 naming it,
    /// never `None` (which the CLI reads as "open your own connection").
    #[test_id(tyk3x5m)]
    #[test]
    fn a_declared_socket_that_does_not_answer_fails_naming_the_service() {
        let dir = testkit::TempDir::new("lc-client-down");
        std::fs::write(dir.join("a-file"), "").unwrap();
        let path = dir.join("a-file").join("sock");
        let (code, out) = super::super::forward(
            path.to_str().unwrap(),
            &["show".to_string(), "sp-x".to_string()],
        );
        assert_eq!(code, 2, "{out}");
        assert!(
            out.starts_with("cannot tell")
                && out.contains("not answering")
                && out.contains(path.to_str().unwrap()),
            "names the socket: {out}"
        );
    }

    /// A virtual clock; `on_sleep` is told the time slept so far.
    #[derive(Default)]
    struct Virtual {
        slept: std::sync::Mutex<std::time::Duration>,
        on_sleep: Option<Box<dyn Fn(std::time::Duration) + Send + Sync>>,
    }

    impl spira_store::lifecycle_row::Pace for Virtual {
        fn now(&self) -> std::time::Duration {
            *self.slept.lock().unwrap()
        }
        fn sleep(&self, d: std::time::Duration) {
            let now = {
                let mut slept = self.slept.lock().unwrap();
                *slept += d;
                *slept
            };
            if let Some(f) = &self.on_sleep {
                f(now);
            }
        }
    }

    use crate::client::configured;

    #[test_id(t4mh5x3)]
    #[test]
    fn a_forwarded_call_waits_out_a_restart_longer_than_its_old_wait() {
        let dir = testkit::TempDir::new("lc-client-restarting");
        let path = dir.join("sock");
        let (bind_at, bound) = (path.clone(), std::sync::atomic::AtomicBool::new(false));
        let clock = std::sync::Arc::new(Virtual {
            on_sleep: Some(Box::new(move |now| {
                if now > super::super::NOT_RUNNING_WAIT + std::time::Duration::from_secs(1)
                    && !bound.swap(true, std::sync::atomic::Ordering::SeqCst)
                {
                    let listener = std::os::unix::net::UnixListener::bind(&bind_at).unwrap();
                    std::thread::spawn(move || {
                        for stream in listener.incoming().flatten() {
                            let mut line = String::new();
                            std::io::BufRead::read_line(
                                &mut std::io::BufReader::new(&stream),
                                &mut line,
                            )
                            .unwrap();
                            std::io::Write::write_all(
                                &mut &stream,
                                b"{\"exit_code\":0,\"len\":2}\nok",
                            )
                            .unwrap();
                        }
                    });
                }
            })),
            ..Virtual::default()
        });
        let declare = [
            ("SPIRA_LC_RETRY_BUDGET_MS", "20000"),
            ("SPIRA_LC_RETRY_BACKOFF_MS", "500"),
            ("SPIRA_LC_RETRY_BACKOFF_MAX_MS", "700"),
        ];
        let answer = configured(&declare, || {
            spira_store::lc_call::paced(clock, || {
                super::super::forward(
                    path.to_str().unwrap(),
                    &["show".to_string(), "sp-a".to_string()],
                )
            })
        });
        assert_eq!(answer, (0, "ok".to_string()));
    }

    #[test_id(tunwp61)]
    #[test]
    fn a_call_whose_attempt_is_still_waiting_says_so_before_it_returns() {
        use std::io::{BufRead, Write};
        let dir = testkit::TempDir::new("lc-client-overdue");
        let path = dir.join("sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let (say, said) = std::sync::mpsc::channel::<String>();
        // Answers only once the client has spoken.
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            std::io::BufReader::new(&stream)
                .read_line(&mut String::new())
                .unwrap();
            let line = said.recv().unwrap();
            (&stream)
                .write_all(b"{\"exit_code\":0,\"len\":2}\nok")
                .unwrap();
            line
        });
        let argv = ["hold".to_string(), "sp-a".to_string()];
        let answer = configured(&[], || {
            let say = (std::time::Duration::from_millis(10), move |line| {
                say.send(line).unwrap()
            });
            super::super::forward_saying(
                path.to_str().unwrap(),
                &argv,
                None,
                std::time::Duration::from_secs(600),
                std::time::Duration::MAX,
                say,
                |_| {},
            )
        });
        assert_eq!((answer.0, answer.1.as_str()), (0, "ok"), "{answer:?}");
        let line = server.join().unwrap();
        assert!(
            line.starts_with("spira-lc: hold: not answered after")
                && line.contains("has not returned")
                && line.contains("under request call:"),
            "{line}"
        );
    }

    #[test_id(t6rkenw)]
    #[test]
    fn a_store_not_running_is_said_before_a_callers_own_bound_cuts_the_client() {
        let bound = std::time::Duration::from_secs(
            spira_config::bounded::CALL_TIMEOUT_SECS.parse().unwrap(),
        );
        // The margin is the client's own start: config resolution ahead of the first connect.
        assert!(super::super::NOT_RUNNING_WAIT + std::time::Duration::from_secs(1) <= bound);
    }

    #[test_id(txaf0bp)]
    #[test]
    fn an_absent_socket_is_store_not_running_after_its_wait() {
        let dir = testkit::TempDir::new("lc-client-not-running");
        let path = dir.join("no-such.sock");
        let wait = std::time::Duration::from_millis(200);
        let (code, out, err) = configured(&[], || {
            super::super::forward_within(
                path.to_str().unwrap(),
                &["hold".to_string(), "sp-a".to_string()],
                None,
                wait,
                wait,
            )
        });
        assert_eq!((code, out.as_str()), (2, ""), "{err}");
        assert!(
            err.contains("store not running")
                && err.contains("nothing was sent")
                && err.contains(path.to_str().unwrap()),
            "{err}"
        );
    }

    #[test_id(t3m5ehj)]
    #[test]
    fn a_served_verb_with_no_store_says_so_on_stderr_and_prints_no_value() {
        let dir = testkit::TempDir::new("lc-client-served-down");
        let path = dir.join("no-such.sock");
        let (code, out, err) = configured(&[], || {
            super::super::served(
                path.to_str().unwrap(),
                &["close".to_string(), "sp-a".to_string()],
                None,
            )
        });
        assert_eq!((code, out.as_str()), (2, ""), "{err}");
        assert!(
            err.contains("store not running") && err.contains(path.to_str().unwrap()),
            "{err}"
        );
    }

    fn replying_socket(replies: Vec<(i32, &'static str)>) -> (testkit::TempDir, String) {
        let dir = testkit::TempDir::new("lc-client-replying");
        let path = dir.join("sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            for (stream, (code, body)) in listener.incoming().flatten().zip(replies) {
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&stream), &mut line)
                    .unwrap();
                let frame = format!("{{\"exit_code\":{code},\"len\":{}}}\n{body}", body.len());
                std::io::Write::write_all(&mut &stream, frame.as_bytes()).unwrap();
            }
        });
        (dir, path.to_str().unwrap().to_string())
    }

    #[test_id(t48z11n)]
    #[test]
    fn an_awaited_answer_that_cannot_tell_is_said_on_stderr_and_prints_no_value() {
        let refused_poll = (2, "no recorded answer");
        let ended_cannot_tell = (
            0,
            r#"{"state":"done","code":2,"output":"no recorded answer"}"#,
        );
        for poll in [refused_poll, ended_cannot_tell] {
            let (_dir, path) = replying_socket(vec![(0, "queued wr-1"), poll]);
            let answer =
                super::super::served(&path, &["close".to_string(), "sp-a".to_string()], None);
            assert_eq!(
                answer,
                (2, String::new(), "no recorded answer".to_string()),
                "{poll:?}"
            );
        }
    }

    #[test_id(t7cxdio)]
    #[test]
    fn an_awaited_answer_the_machine_gave_stays_on_stdout() {
        let (_dir, path) = replying_socket(vec![
            (0, "queued wr-1"),
            (0, r#"{"state":"done","code":3,"output":"refused"}"#),
        ]);
        let answer = super::super::served(&path, &["close".to_string(), "sp-a".to_string()], None);
        assert_eq!(
            (answer.0, answer.1.as_str()),
            (3, "refused"),
            "{}",
            answer.2
        );
    }

    fn serve_once(
        reply: &'static [u8],
    ) -> (std::os::unix::net::UnixStream, std::thread::JoinHandle<()>) {
        let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
        let h = std::thread::spawn(move || {
            let mut line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(&server), &mut line).unwrap();
            std::io::Write::write_all(&mut &server, reply).unwrap();
        });
        (client, h)
    }

    #[test_id(tpaj84r)]
    #[test]
    fn a_lost_reply_is_cannot_tell_never_a_fallback() {
        for reply in [
            &b""[..],
            b"not json\n",
            b"{\"exit_code\":0}\n",
            b"{\"exit_code\":0,\"len\":9}\nshort",
        ] {
            let (client, h) = serve_once(reply);
            let (code, out, _) = super::super::exchange(client, &["close".to_string()], None);
            h.join().unwrap();
            assert_eq!(code, 2, "{reply:?}");
            assert!(out.starts_with("cannot tell"), "{out}");
        }
    }

    fn flaky_socket(
        drops: usize,
    ) -> (
        testkit::TempDir,
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::Ordering;
        let dir = testkit::TempDir::new("lc-client-flaky");
        let path = dir.join("sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let n = count.fetch_add(1, Ordering::SeqCst);
                let mut line = String::new();
                std::io::BufRead::read_line(&mut std::io::BufReader::new(&stream), &mut line)
                    .unwrap();
                if n >= drops {
                    std::io::Write::write_all(&mut &stream, b"{\"exit_code\":0,\"len\":2}\nok")
                        .unwrap();
                }
            }
        });
        (dir, path.to_str().unwrap().to_string(), seen)
    }

    #[test_id(twfdev9)]
    #[test]
    fn a_read_dropped_by_a_restarting_service_is_answered_on_the_next_try() {
        let (_dir, path, seen) = flaky_socket(2);
        let (code, out, _) = configured(&[], || {
            super::super::forward_with(&path, &["content".to_string(), "list".to_string()], None)
        });
        assert_eq!((code, out.as_str()), (0, "ok"));
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[test_id(ty3emwm)]
    #[test]
    fn a_write_dropped_by_a_restarting_service_is_sent_again_and_answered() {
        let (_dir, path, seen) = flaky_socket(1);
        let (code, out, err) = configured(&[], || {
            super::super::forward_with(&path, &["hold".to_string(), "sp-a".to_string()], None)
        });
        assert_eq!((code, out.as_str()), (0, "ok"), "{err}");
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test_id(tmbx0ld)]
    #[test]
    fn a_whole_reply_is_passed_through() {
        let (client, h) = serve_once(b"{\"exit_code\":3,\"len\":2}\nhi");
        assert_eq!(
            super::super::exchange(client, &["x".to_string()], None),
            (3, "hi".to_string(), String::new())
        );
        h.join().unwrap();
    }
}
