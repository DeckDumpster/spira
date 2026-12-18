use super::*;

#[test_id(tdav8ge)]
#[test]
fn a_stopping_server_answers_what_is_queued_and_removes_its_path() {
    let _env = testkit::env_read();
    use super::accept_until_stopped;
    use std::io::BufReader;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    let dir = testkit::TempDir::new("lc-drain");
    let path = dir.join("sock");
    let path_str = path.to_str().unwrap().to_string();
    let listener = UnixListener::bind(&path).unwrap();
    let stopping = AtomicBool::new(false);
    let stop = super::Stop::new(&stopping).unwrap();
    let mut first = UnixStream::connect(&path).unwrap();
    std::io::Write::write_all(&mut first, b"x\n").unwrap();
    let (began_tx, began) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let began_tx = std::sync::Mutex::new(began_tx);
    let mut queued = None;
    std::thread::scope(|scope| {
        let stop = &stop;
        let queued = &mut queued;
        let path = &path;
        scope.spawn(move || {
            began.recv().unwrap();
            let mut late = UnixStream::connect(path).unwrap();
            std::io::Write::write_all(&mut late, b"y\n").unwrap();
            stop.signal();
            *queued = Some(late);
            release.send(()).unwrap();
        });
        let (released, began_tx) = (&released, &began_tx);
        accept_until_stopped(
            &listener,
            &path_str,
            scope,
            stop,
            move |stream: UnixStream| {
                let _ = began_tx.lock().unwrap().send(());
                let _ = released.lock().unwrap().recv();
                let mut line = String::new();
                std::io::BufRead::read_line(&mut BufReader::new(&stream), &mut line).unwrap();
                std::io::Write::write_all(&mut &stream, b"served\n").unwrap();
            },
        );
    });
    let mut line = String::new();
    std::io::BufRead::read_line(&mut BufReader::new(&first), &mut line).unwrap();
    assert_eq!(
        line, "served\n",
        "the request taken before the stop is answered"
    );
    let late = queued.expect("a connection was made while the request was held");
    let mut line = String::new();
    std::io::BufRead::read_line(&mut BufReader::new(&late), &mut line).unwrap();
    assert_eq!(
        line, "served\n",
        "a connection queued at the stop is answered"
    );
    assert_eq!(
        UnixStream::connect(&path).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

#[test_id(thcqxxx)]
#[test]
fn the_drain_bound_leaves_the_unit_its_stop_timeout() {
    let _env = testkit::env_read();
    assert_eq!(super::DRAIN_BOUND, std::time::Duration::from_secs(60));
    for unit in ["lc-serve.service", "spira-lc.service"] {
        let text = std::fs::read_to_string(
            spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join("systemd")
                .join(unit),
        )
        .unwrap();
        let stop: u64 = text
            .lines()
            .find_map(|l| l.strip_prefix("TimeoutStopSec="))
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            std::time::Duration::from_secs(stop)
                > super::DRAIN_BOUND + std::time::Duration::from_secs(15),
            "{unit}: TimeoutStopSec={stop}"
        );
    }
}

/// The one handler thread of a test is the only user of the world while the scope runs.
struct Lent<'a>(&'a World);

unsafe impl Sync for Lent<'_> {}

unsafe impl Send for Lent<'_> {}

/// `argv` through the server's real reader, answer and reply on a connection that
/// `accept_until_stopped` took, with the stop signalled while the handler has the request.
fn stopped_during(w: &World, argv: &[&str], stop: &super::Stop) -> (i32, String, String) {
    use std::os::unix::net::UnixListener;
    let dir = testkit::TempDir::new("lc-drain-hold");
    let path = dir.join("sock");
    let listener = UnixListener::bind(&path).unwrap();
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let client = std::os::unix::net::UnixStream::connect(&path).unwrap();
    let asked = std::thread::spawn(move || crate::client::exchange(client, &argv, None));
    let flights = super::Flights::default();
    let lent = Lent(w);
    std::thread::scope(|scope| {
        let (lent, flights) = (&lent, &flights);
        super::accept_until_stopped(
            &listener,
            path.to_str().unwrap(),
            scope,
            stop,
            move |stream| {
                let (w, content) = (lent.0, Content::default());
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let (req, _) = super::read_request(&mut reader).unwrap().unwrap();
                stop.signal();
                let (mut m, mut b) = (w, w);
                let ans = super::answer(
                    req,
                    &mut m,
                    &mut b,
                    &content,
                    &|| Err("no run dir here".to_string()),
                    crate::control::served::process().now(),
                );
                flights.serve(stream.try_clone().unwrap(), |_| {
                    super::reply_then_settle(&stream, &ans, false, || {}, &mut |id, reason| {
                        crate::reconcile_content::settle_owed(&mut b, id, reason)
                    });
                });
            },
        );
    });
    asked.join().unwrap()
}

#[test_id(tcynfo3)]
#[test]
fn a_hold_taken_before_the_stop_is_answered_and_durable() {
    let _env = testkit::env_read();
    let w = World::new();
    filed(&w, "sp-a");
    let flag = std::sync::atomic::AtomicBool::new(false);
    let stop = super::Stop::new(&flag).unwrap();
    let got = stopped_during(&w, &["hold", "sp-a", "wait", "--reason", "x"], &stop);
    assert_eq!(got.0, 0, "{got:?}");
    assert_eq!(
        over(&w, &Content::default(), &["held", "sp-a", "wait"], None).0,
        0
    );
}

/// `argv` on a connection taken by an accept loop on its own thread, `handle` serving it as
/// one of `flights`; a handler that never ends leaves the test free to fail.
struct Serving {
    flights: std::sync::Arc<super::Flights>,
    stop: std::sync::Arc<super::Stop<'static>>,
    finished: std::sync::mpsc::Receiver<()>,
    asked: std::thread::JoinHandle<(i32, String, String)>,
    _dir: testkit::TempDir,
}

fn leaked_stop() -> std::sync::Arc<super::Stop<'static>> {
    let flag = Box::leak(Box::new(std::sync::atomic::AtomicBool::new(false)));
    std::sync::Arc::new(super::Stop::new(flag).unwrap())
}

fn serving(
    argv: &[&str],
    handle: impl Fn(std::os::unix::net::UnixStream) + Send + Sync + 'static,
) -> Serving {
    use std::os::unix::net::{UnixListener, UnixStream};
    let dir = testkit::TempDir::new("lc-drain-serving");
    let path = dir.join("sock");
    let listener = UnixListener::bind(&path).unwrap();
    let client = UnixStream::connect(&path).unwrap();
    let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
    let asked = std::thread::spawn(move || crate::client::exchange(client, &argv, None));
    let flights = std::sync::Arc::new(super::Flights::default());
    let stop = leaked_stop();
    let (done, finished) = std::sync::mpsc::channel::<()>();
    {
        let (flights, stop) = (flights.clone(), stop.clone());
        std::thread::spawn(move || {
            std::thread::scope(|scope| {
                super::accept_until_stopped(
                    &listener,
                    path.to_str().unwrap(),
                    scope,
                    &stop,
                    |stream| flights.serve(stream, &handle),
                )
            });
            let _ = done.send(());
        });
    }
    Serving {
        flights,
        stop,
        finished,
        asked,
        _dir: dir,
    }
}

#[test_id(tl1081l)]
#[test]
fn a_handler_that_never_finishes_is_answered_by_name_at_the_drain_bound() {
    let _env = testkit::env_read();
    use std::sync::{mpsc, Mutex};
    let (hold, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (began_tx, began) = mpsc::channel::<()>();
    let began_tx = Mutex::new(began_tx);
    let Serving {
        flights,
        stop,
        finished,
        asked,
        _dir,
    } = serving(&["held"], move |stream| {
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        super::read_request(&mut reader).unwrap();
        began_tx.lock().unwrap().send(()).unwrap();
        let _ = held.lock().unwrap().recv();
    });
    began
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    stop.signal();
    let (verdict_tx, verdict) = mpsc::channel();
    let drained = std::thread::spawn(move || {
        let r = super::drain(
            &flights,
            &stop,
            &finished,
            std::time::Duration::from_millis(200),
            || {},
        );
        verdict_tx.send(r).unwrap();
    });
    let (n, m) = verdict
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the drain returns instead of joining a handler that never finishes");
    assert_eq!((n, m), (1, 1));
    let (code, out, _) = asked.join().unwrap();
    assert_eq!(code, 2);
    assert!(out.contains("stopped for a restart"), "{out}");
    hold.send(()).unwrap();
    drained.join().unwrap();
}

#[test_id(txsus4t)]
#[test]
fn sigterm_sets_the_stop_flag_instead_of_ending_the_process() {
    let _env = testkit::env_read();
    extern "C" {
        fn raise(sig: i32) -> i32;
    }
    let stop = super::stop_on_sigterm().unwrap();
    let woken = || {
        stop.wait(super::Idle::Drain, None, Some(std::time::Duration::ZERO))
            .woken
    };
    assert!(!super::STOPPING.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!woken());
    // SAFETY: the handler installed above touches only atomics and calls write(2).
    unsafe { raise(15) };
    assert!(super::STOPPING.load(std::sync::atomic::Ordering::SeqCst));
    assert!(woken(), "a thread blocked on the stop is woken");
}

/// The timeouts `stop`'s idle waits are given, as each wait begins.
fn recorded(
    stop: &super::Stop,
) -> std::sync::mpsc::Receiver<(super::Idle, Option<std::time::Duration>)> {
    let (tx, rx) = std::sync::mpsc::channel();
    *stop.waits.lock().unwrap() = Some(tx);
    rx
}

/// Caps a wait on another thread's signal, so a lost wake fails the test instead of hanging it.
const CAP: std::time::Duration = std::time::Duration::from_secs(5);

#[test_id(tznrm10)]
#[test]
fn no_idle_wait_of_the_accept_loop_or_the_drain_has_a_finite_timeout() {
    let _env = testkit::env_read();
    use super::Idle;
    let stop = leaked_stop();
    let waits = recorded(&stop);
    let dir = testkit::TempDir::new("lc-drain-idle");
    let path = dir.join("sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let accepting = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::scope(|scope| {
                super::accept_until_stopped(&listener, path.to_str().unwrap(), scope, &stop, |_| {})
            });
            let _ = done.send(());
        })
    };
    let drained = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            super::drain(
                &super::Flights::default(),
                &stop,
                &finished,
                super::DRAIN_BOUND,
                || {},
            )
        })
    };
    let mut seen: Vec<(Idle, Option<std::time::Duration>)> = Vec::new();
    while !([Idle::Accept, Idle::Drain]
        .iter()
        .all(|w| seen.iter().any(|(s, _)| s == w)))
    {
        seen.push(
            waits
                .recv_timeout(CAP)
                .expect("both threads reach an idle wait"),
        );
    }
    stop.signal();
    accepting.join().unwrap();
    assert_eq!(drained.join().unwrap(), (0, 0));
    seen.extend(waits.try_iter());
    let finite: std::collections::BTreeSet<String> = seen
        .iter()
        .filter(|(_, t)| t.is_some())
        .map(|w| format!("{w:?}"))
        .collect();
    assert!(
        finite.is_empty(),
        "idle waits that wake on a timer: {finite:?}"
    );
}

#[test_id(txiug51)]
#[test]
fn an_idle_accept_loop_returns_once_the_stop_is_signalled_with_no_connection() {
    let _env = testkit::env_read();
    let stop = leaked_stop();
    let waits = recorded(&stop);
    let dir = testkit::TempDir::new("lc-drain-idle-stop");
    let path = dir.join("sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let (returned_tx, returned) = std::sync::mpsc::channel();
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let started = std::thread::scope(|scope| {
                super::accept_counting_idle(
                    &listener,
                    path.to_str().unwrap(),
                    scope,
                    &stop,
                    |_| {},
                    Default::default(),
                )
            });
            let _ = returned_tx.send(started);
        });
    }
    waits
        .recv_timeout(CAP)
        .expect("the loop reaches its idle wait");
    stop.signal();
    assert_eq!(
        returned.recv_timeout(CAP),
        Ok(0),
        "the stop alone ends the loop, which started no worker"
    );
}

#[test_id(tcjefyo)]
#[test]
fn an_accept_thread_that_dies_without_a_stop_does_not_leave_the_drain_blocked() {
    let _env = testkit::env_read();
    let stop = leaked_stop();
    let waits = recorded(&stop);
    let (done, finished) = std::sync::mpsc::channel::<()>();
    let (verdict_tx, verdict) = std::sync::mpsc::channel();
    {
        let stop = stop.clone();
        std::thread::spawn(move || {
            verdict_tx.send(super::drain(
                &super::Flights::default(),
                &stop,
                &finished,
                super::DRAIN_BOUND,
                || {},
            ))
        });
    }
    waits
        .recv_timeout(CAP)
        .expect("the drain reaches its idle wait");
    let died = std::thread::spawn(move || {
        super::accept_then_report(&stop, done, || panic!("the accept loop dies"))
    });
    assert!(died.join().is_err());
    assert_eq!(verdict.recv_timeout(CAP), Ok((0, 0)));
}

#[test_id(ttfbbd2)]
#[test]
fn the_drain_calls_on_stop_once_before_it_waits_for_the_connections() {
    let _env = testkit::env_read();
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{mpsc, Arc};
    let (done, finished) = mpsc::channel::<()>();
    let calls = Arc::new(AtomicUsize::new(0));
    let (verdict_tx, verdict) = mpsc::channel();
    let counted = calls.clone();
    std::thread::spawn(move || {
        let flights = super::Flights::default();
        let flag = AtomicBool::new(true);
        let stop = super::Stop::new(&flag).unwrap();
        let r = super::drain(&flights, &stop, &finished, super::DRAIN_BOUND, move || {
            counted.fetch_add(1, Ordering::SeqCst);
            done.send(()).unwrap();
        });
        let _ = verdict_tx.send(r);
    });
    let got = verdict
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("on_stop runs before the wait it ends");
    assert_eq!(got, (0, 0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test_id(tsuq0xl)]
#[test]
fn a_held_watch_is_answered_when_the_server_is_told_to_stop() {
    let _env = testkit::env_read();
    use crate::control::store::Store;
    use runtime::ports::VirtualClock;
    use state_store::conformance::Interpose;
    use state_store::{Config, Contract, MemBackend, Ports};
    use std::sync::{mpsc, Arc};
    let contract = Contract::open(
        Interpose::new(MemBackend::new()),
        Ports::virtual_clock(&VirtualClock::new(1_000_000)),
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    let store = Arc::new(Store::new(contract, 1_000));
    let head = store.contract().head().unwrap().to_string();
    let (waiting_tx, waiting) = mpsc::channel();
    store.contract().backend().after_nth_log(2, move || {
        let _ = waiting_tx.send(());
    });
    let served = store.clone();
    let Serving {
        flights,
        stop,
        finished,
        asked,
        _dir,
    } = serving(
        &[
            "watch",
            "lifecycle/",
            "--from-rev",
            &head,
            "--wait-ms",
            "30000",
        ],
        move |stream| {
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let (req, _) = super::read_request(&mut reader).unwrap().unwrap();
            let (code, out) = crate::control::verbs::run(
                &served,
                &req.argv,
                crate::control::served::process().now(),
            );
            super::write_raw(&stream, code, &out, "", false, None).unwrap();
        },
    );
    waiting
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("the watch is held in its wait");
    stop.signal();
    let (verdict_tx, verdict) = mpsc::channel();
    std::thread::spawn(move || {
        let r = super::drain(&flights, &stop, &finished, super::DRAIN_BOUND, || {
            super::end_watches(Some(Ok(store)))
        });
        let _ = verdict_tx.send(r);
    });
    let got = verdict
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("the drain does not wait out the watch's hold");
    assert_eq!(got, (1, 0));
    let (code, out, _) = asked.join().unwrap();
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("progress_rev"), "{out}");
}

#[test_id(t5ggz4r)]
#[test]
fn the_stop_lines_are_stamped_and_carry_the_drain_milliseconds() {
    let _env = testkit::env_read();
    assert_eq!(
        super::stopping_line(2, 0),
        format!(
            "spira-lc serve: {} stopping: 2 in flight",
            spira_lc::sections::rfc3339(0)
        )
    );
    let took = std::time::Duration::from_millis(37);
    assert_eq!(
        super::stopped_line(2, took, 1, 0),
        format!(
            "spira-lc serve: {} stopped after draining 2 in 37 ms, answered 1 at the bound",
            spira_lc::sections::rfc3339(0)
        )
    );
    assert!(spira_lc::sections::rfc3339(0).starts_with("1970-01-01T00:00:00"));
}

fn door_of(work: super::Work, deadline: std::time::Duration) -> super::Door {
    super::Door {
        ledger: super::Ledger::new(std::time::Duration::from_secs(60)),
        work,
        deadlines: super::super::Deadlines {
            default: deadline,
            ..three_seconds()
        },
        task_reads: None,
        host: crate::control::served::process(),
    }
}

/// A drain that has seen the stop, with nothing in flight.
fn drained() {
    let stop = leaked_stop();
    stop.signal();
    let (_done, finished) = std::sync::mpsc::channel::<()>();
    let flights = super::Flights::default();
    super::drain(&flights, &stop, &finished, std::time::Duration::ZERO, || {});
}

/// The slow-log lines of one `list-duties` that took 1500 ms, called and counted around `between`.
fn slow_call_lines(between: impl FnOnce()) -> String {
    let dir = testkit::TempDir::new("lc-restart-mark");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let work: super::Work = std::sync::Arc::new(|_| crate::callers::Answer::out(0, String::new()));
    let door = door_of(work, std::time::Duration::from_secs(3));
    let now = std::time::Instant::now();
    let req = super::Request {
        argv: vec!["list-duties".into()],
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
        because: None,
    };
    let peer = super::Peer {
        pid: None,
        uid: None,
    };
    let called = super::call_request(req, peer, &door, now, now);
    between();
    super::count_answer(&called, std::time::Duration::from_millis(1500));
    std::fs::read_to_string(&log).unwrap()
}

#[test_id(tnjgdor)]
#[test]
fn a_slow_request_made_before_ready_is_marked_as_a_restarts_even_if_it_ends_after() {
    let _startup = super::Startup::begin();
    let got = slow_call_lines(|| super::notify_ready(None).unwrap());
    assert!(got.contains("\tREQUEST\t"), "{got}");
    assert!(got.trim_end().ends_with("\trestart=1"), "{got}");
}

#[test_id(twduf9f)]
#[test]
fn a_slow_request_made_after_ready_carries_no_restart_mark() {
    let _startup = super::Startup::begin();
    super::notify_ready(None).unwrap();
    let got = slow_call_lines(|| {});
    assert!(got.contains("\tREQUEST\t"), "{got}");
    assert!(!got.contains("restart="), "{got}");
}

#[test_id(tevpkpa)]
#[test]
fn a_slow_request_made_while_up_stays_unmarked_when_the_stop_comes_before_it_ends() {
    let got = slow_call_lines(drained);
    assert!(got.contains("\tREQUEST\t"), "{got}");
    assert!(!got.contains("restart="), "{got}");
}

#[test_id(twbihye)]
#[test]
fn a_slow_request_made_during_the_drain_is_marked_as_a_restarts() {
    drained();
    let got = slow_call_lines(|| {});
    assert!(got.trim_end().ends_with("\trestart=1"), "{got}");
}

#[test_id(tly8ple)]
#[test]
fn a_request_the_drain_refuses_at_its_bound_is_logged_cut_with_the_restart_mark() {
    use std::sync::{mpsc, Arc, Mutex};
    let dir = testkit::TempDir::new("lc-drain-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (hold, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (began_tx, began) = mpsc::channel::<()>();
    let began_tx = Mutex::new(began_tx);
    let work: super::Work = Arc::new(move |_| {
        began_tx.lock().unwrap().send(()).unwrap();
        let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        crate::callers::Answer::out(0, String::new())
    });
    let door = door_of(work, std::time::Duration::from_secs(30));
    let Serving {
        flights,
        stop,
        finished,
        asked,
        _dir,
    } = serving(&["list-duties"], move |stream| {
        super::serve_one(stream, None, std::time::Instant::now(), &door)
    });
    began.recv_timeout(CAP).unwrap();
    stop.signal();
    let got = super::drain(
        &flights,
        &stop,
        &finished,
        std::time::Duration::from_millis(50),
        || {},
    );
    assert_eq!(got, (1, 1));
    assert!(asked.join().unwrap().1.contains("stopped for a restart"));
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let fields: Vec<&str> = text.trim_end().split('\t').collect();
    assert_eq!(
        (fields.get(1), fields.get(4), fields.last()),
        (
            Some(&"list-duties"),
            Some(&"REQUEST-CUT"),
            Some(&"restart=1")
        ),
        "{text}"
    );
    drop(hold);
}

#[test_id(t8lnhpp)]
#[test]
fn a_resent_write_waiting_on_a_send_that_cannot_reach_the_content_store_is_marked() {
    use std::sync::{mpsc, Arc, Mutex};
    use std::time::Duration;
    let dir = testkit::TempDir::new("lc-resent-unreachable");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(released);
    let (queried_tx, queried) = mpsc::channel::<()>();
    let queried_tx = Mutex::new(queried_tx);
    let work: super::Work = Arc::new(move |_| {
        let _ = crate::db::Conn::unreachable().query("SELECT 1");
        let _ = queried_tx.lock().unwrap().send(());
        let _ = released.lock().unwrap().recv();
        crate::callers::Answer::out(0, String::new())
    });
    let door = Arc::new(door_of(work, Duration::from_millis(100)));
    let first = super::send_cut_after(&door, &["note-it"], Some("one"), move || {
        queried
            .recv_timeout(Duration::from_secs(5))
            .expect("the work tries the content store");
    });
    let again = super::send(&door, &["note-it"], Some("one"));
    release.send(()).unwrap();
    assert_eq!((first.0, again.0), (2, 2));
    let text = std::fs::read_to_string(&log).unwrap();
    let marked = text
        .lines()
        .filter(|l| l.contains("REQUEST-CUT") && l.ends_with("\tcontent_store_unreachable=1"))
        .count();
    assert_eq!(marked, 2, "{text}");
}
