use super::*;

#[test_id(trztch4)]
#[test]
fn a_write_held_past_its_request_deadline_answers_cannot_tell_and_never_commits() {
    let _env = testkit::env_read();
    use state_store::{
        contract::{Config, Contract, Ports},
        MemBackend, Object, Request, Txn,
    };
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    let c = Arc::new(
        Contract::open(
            MemBackend::new(),
            Ports::virtual_clock(&runtime::ports::VirtualClock::new(0)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap(),
    );
    let worker = Arc::clone(&c);
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let (done, done_rx) = std::sync::mpsc::channel();
    let limit = Duration::from_millis(30);
    let received = Instant::now();
    let out = super::within(limit, move || {
        let _deadline = super::bind_deadline(received, limit);
        let _ = release_rx.recv();
        let r = worker.txn(
            &Txn::new().put("late", Object::new(serde_json::json!(1))),
            &Request::new("1", "t", "w"),
        );
        let _ = done.send(state_store::wire::answer(&r));
    });
    assert!(out.is_err());
    drop(release);
    let (code, text) = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!((code, text.as_str()), (2, r#"{"cannot_tell":"deadline"}"#));
    assert!(
        c.get("late").unwrap().is_none(),
        "the abandoned write never commits"
    );
}

/// law-calls-have-deadlines: a store call is abandoned at the configured default; only the brokered batch verbs keep the longer bound.
#[test_id(tr82uyg)]
#[test]
fn a_store_call_is_abandoned_at_the_configured_default_and_only_batch_verbs_wait_longer() {
    let _env = testkit::env_read();
    let d = |v: &str| dl(&[v.to_string(), "x".to_string()]);
    for verb in [
        "show", "list", "event", "fact", "cut", "land", "stats", "content", "audits", "ops-view",
        "",
    ] {
        assert_eq!(d(verb), std::time::Duration::from_millis(1000), "{verb}");
    }
    let watch = |wait: &[&str]| {
        dl(&["watch", "p/", "--from-rev", "0"]
            .iter()
            .chain(wait)
            .map(|s| s.to_string())
            .collect::<Vec<_>>())
    };
    assert_eq!(
        watch(&["--wait-ms", "2000"]),
        std::time::Duration::from_millis(3500)
    );
    assert_eq!(watch(&[]), std::time::Duration::from_millis(31_500));
    assert_eq!(
        watch(&["--wait-ms", "30000"]),
        std::time::Duration::from_millis(31_500)
    );
    assert_eq!(
        watch(&["--wait-ms", "99999"]),
        std::time::Duration::from_millis(31_500)
    );
    assert_eq!(
        watch(&["--wait-ms", "x"]),
        std::time::Duration::from_millis(31_500)
    );
    assert_eq!(d("work"), crate::db::QUERY_DEADLINE);
    let w = |v: &str| dl(&["work".to_string(), "sp-x".to_string(), v.to_string()]);
    for verb in ["show", "note", "done"] {
        assert_eq!(w(verb), crate::db::QUERY_DEADLINE, "{verb}");
    }
    for verb in [
        "submit",
        "file-followup",
        "split",
        "ack",
        "blocked",
        "superseded-by",
        "stack-on",
        "groom",
        "queue",
        "ask",
        "file",
    ] {
        assert!(
            crate::work::exec_verb(verb),
            "{verb}: a program-running verb is recorded for the scheduler"
        );
        assert_eq!(
            w(verb),
            crate::db::QUERY_DEADLINE,
            "{verb}: recording is a plain store write, so it keeps the store-call deadline"
        );
    }
    for verb in [
        "read",
        "list",
        "search",
        "open-items",
        "fence",
        "note-on",
        "label-add",
        "label-remove",
    ] {
        assert!(!crate::work::exec_verb(verb), "{verb}");
        assert_eq!(
            w(verb),
            super::TOOL_DEADLINE,
            "{verb}: answered in the service, with the bound it had"
        );
    }
}

fn door_of(work: super::Work) -> Arc<super::Door> {
    let deadlines = super::Deadlines::of(Duration::from_millis(1000));
    Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines,
        task_reads: None,
        host: crate::control::served::process(),
    })
}

#[test_id(tlv64af)]
#[test]
fn a_watch_holding_two_seconds_is_not_cut_by_a_one_second_request_cutoff() {
    let _env = testkit::env_read();
    let (bound_tx, bound_rx) = std::sync::mpsc::channel();
    let work: super::Work = Arc::new(move |_| {
        let _ = bound_tx.send(state_store::phases::deadline());
        crate::callers::Answer {
            code: 0,
            stdout: "idle".into(),
            stderr: String::new(),
            cert_log: None,
            owed: Default::default(),
            rejudge: false,
        }
    });
    let door = door_of(work);
    let received = std::time::Instant::now();
    let req = super::Request {
        argv: ["watch", "p/", "--from-rev", "0", "--wait-ms", "2000"]
            .map(String::from)
            .to_vec(),
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
    };
    let called = super::call_request(
        req,
        super::Peer {
            pid: None,
            uid: None,
        },
        &door,
        received,
        received,
    );
    assert_eq!((called.ans.code, called.ans.stdout.as_str()), (0, "idle"));
    let bound = bound_rx
        .recv()
        .unwrap()
        .expect("the work runs under a bound deadline");
    assert_eq!(
        bound,
        received + Duration::from_millis(3500),
        "the watch is cut at its hold plus margin, not the default"
    );
}

/// One watch through `call_request`, received `late` before its work can start.
fn watch_taken_up_late(argv: &[&str], late: Duration, work: super::Work) -> (i32, String) {
    let received = std::time::Instant::now() - late;
    let req = super::Request {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
    };
    let peer = super::Peer {
        pid: None,
        uid: None,
    };
    let called = super::call_request(req, peer, &door_of(work), received, received);
    (called.ans.code, called.ans.stdout)
}

#[test_id(tfamt5e)]
#[test]
fn a_watch_taken_up_late_is_answered_at_the_end_of_its_hold_not_cut() {
    let _env = testkit::env_read();
    use state_store::{Config, Contract, MemBackend, MonotonicClock, Ports};
    let ports = Ports {
        mono: Arc::new(MonotonicClock::new()),
        wall: Arc::new(MonotonicClock::new()),
        watch_slice: None,
        watch_page: 16,
    };
    let config = Config {
        min_lock_ttl_ms: 1_000,
    };
    let store = Contract::open(MemBackend::new(), ports, config).unwrap();
    let work: super::Work = Arc::new(move |req| {
        let wait = crate::flag(&req.argv, "--wait-ms").unwrap();
        store.watch("p/", 0, wait.parse().unwrap()).unwrap();
        crate::callers::Answer::out(0, "idle".into())
    });
    let got = watch_taken_up_late(
        &["watch", "p/", "--from-rev", "0", "--wait-ms", "850"],
        Duration::from_millis(800),
        work,
    );
    assert_eq!(got, (0, "idle".to_string()));
}

#[test_id(t62p4yb)]
#[test]
fn a_watch_taken_up_late_holds_only_until_receipt_plus_its_wait() {
    let _env = testkit::env_read();
    let late = Duration::from_millis(800);
    let handed = |wait: &[&str]| {
        let work: super::Work = Arc::new(|req| {
            let wait = crate::flag(&req.argv, "--wait-ms").unwrap_or_default();
            crate::callers::Answer::out(0, wait)
        });
        let argv = [&["watch", "p/", "--from-rev", "0"][..], wait].concat();
        let before = std::time::Instant::now();
        let (code, out) = watch_taken_up_late(&argv, late, work);
        assert_eq!(code, 0, "{out}");
        (out, late + before.elapsed())
    };
    let cases: [(&[&str], u64); 3] = [
        (&["--wait-ms", "2000"], 2000),
        (&[], state_store::MAX_WATCH_WAIT_MS),
        (&["--wait-ms", "500"], 500),
    ];
    for (wait, asked) in cases {
        let asked = Duration::from_millis(asked);
        let (out, spent_at_most) = handed(wait);
        let out = Duration::from_millis(out.parse().unwrap());
        assert!(out <= asked.saturating_sub(late), "{wait:?}: {out:?}");
        assert!(
            out + Duration::from_millis(1) > asked.saturating_sub(spent_at_most),
            "{wait:?}: {out:?}"
        );
    }
    for refused in ["30001", "x"] {
        assert_eq!(
            handed(&["--wait-ms", refused]).0,
            refused,
            "a wait the store refuses reaches it as sent"
        );
    }
}

#[test_id(t8afrje)]
#[test]
fn a_watchs_client_waits_past_its_cut_as_long_as_an_ordinary_calls_client_does() {
    let _env = testkit::env_read();
    let room = spira_store::lc_call::DEADLINE - Duration::from_millis(super::MAX_CONFIGURED_MS);
    for wait in ["0", "6000", "30000"] {
        let argv = ["watch", "p/", "--from-rev", "0", "--wait-ms", wait].map(String::from);
        assert!(
            spira_store::lc_call::call_wait(&argv) >= dl(&argv) + room,
            "{wait}"
        );
    }
}

#[test_id(taumz8o)]
#[test]
fn a_call_that_may_reach_the_margin_reader_is_given_the_query_deadline_at_both_ends() {
    let _env = testkit::env_read();
    for verb in ["change-duty", "close-duty", "grant-duty"] {
        let argv = [verb, "du-1"].map(String::from);
        assert_eq!(dl(&argv), crate::db::QUERY_DEADLINE, "{verb}");
        assert!(spira_store::lc_call::call_wait(&argv) > dl(&argv), "{verb}");
    }
}

#[test_id(tqvecu8)]
#[test]
fn a_zero_wait_watch_is_cut_at_the_margin() {
    let _env = testkit::env_read();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let work: super::Work = Arc::new(move |_| {
        let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        crate::callers::Answer::out(0, "idle".into())
    });
    let deadlines = super::Deadlines {
        watch_margin: Duration::from_millis(20),
        ..test_deadlines()
    };
    let door = Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines,
        task_reads: None,
        host: crate::control::served::process(),
    });
    let got = send(
        &door,
        &["watch", "p/", "--from-rev", "0", "--wait-ms", "0"],
        None,
    );
    assert_eq!(got, (2, "cannot tell: deadline".to_string()));
    drop(release);
}

#[test_id(t5bw0o8)]
#[test]
fn deadlines_come_from_config_and_bad_config_refuses_naming_its_key() {
    let _env = testkit::env_read();
    let ok = super::deadlines_from(config(Some("800"))).unwrap();
    assert_eq!(ok.default, Duration::from_millis(800));
    for deadline in [None, Some("4000"), Some("0")] {
        let err = super::deadlines_from(config(deadline)).unwrap_err();
        assert!(err.contains("spira.lc_request_deadline_ms"), "{err}");
    }
}

#[test_id(tnfn8dy)]
#[test]
fn a_composed_verb_keeps_the_configured_default_and_only_its_sweeps_are_batch_jobs() {
    let _env = testkit::env_read();
    let d = |v: &str| dl(&[v.to_string(), "x".to_string()]);
    for verb in [
        "close",
        "reopen",
        "reconcile-closed",
        "close-ask",
        "hold",
        "unhold",
        "drop",
        "disposition",
        "held",
        "reply",
        "content",
    ] {
        assert_eq!(d(verb), std::time::Duration::from_millis(1000), "{verb}");
    }
    for verb in crate::composed::SWEEPS {
        assert_eq!(d(verb), crate::db::QUERY_DEADLINE, "{verb}");
    }
    let content = |args: &[&str]| {
        let argv: Vec<String> = std::iter::once(&"reconcile-content")
            .chain(args)
            .map(|a| a.to_string())
            .collect();
        dl(&argv)
    };
    assert_eq!(content(&["--since-seq", "5"]), test_deadlines().default);
    assert_eq!(content(&[]), crate::db::QUERY_DEADLINE);
    assert_eq!(content(&["--apply"]), crate::db::QUERY_DEADLINE);
}

#[test_id(tm9q4t5)]
#[test]
fn a_write_the_server_cut_at_its_deadline_is_resent_under_its_id_and_applied_once() {
    use std::io::{BufRead, Read, Write};
    let dir = testkit::TempDir::new("lc-serve-resend");
    let path = dir.join("sock");
    let toml = spira_config::process::fixture_toml(dir.path(), &[]);
    let _env = testkit::env(&[(spira_config::process::TOML_ENV, toml.to_str())]);
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let r = rig(true, fifty_ms());
    let (door, notes) = (Arc::clone(&r.door), Arc::clone(&r.notes));
    let ids = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
    let seen = Arc::clone(&ids);
    std::thread::spawn(move || {
        let mut first = true;
        for stream in listener.incoming().flatten() {
            let mut head = String::new();
            std::io::BufReader::new(&stream)
                .read_line(&mut head)
                .unwrap();
            let parsed: serde_json::Value = serde_json::from_str(head.trim()).unwrap();
            seen.lock()
                .unwrap()
                .push(parsed["request_id"].as_str().map(str::to_string));
            let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
            (&client).write_all(head.as_bytes()).unwrap();
            let mut got = Vec::new();
            std::thread::scope(|scope| {
                scope.spawn(|| super::serve_one(server, None, std::time::Instant::now(), &door));
                (&client).read_to_end(&mut got).unwrap();
            });
            if first {
                notes.release();
                let id = parsed["request_id"].as_str().unwrap();
                assert!(
                    door.ledger.await_done(id, Duration::from_secs(5)),
                    "the released write never recorded its answer for {id}"
                );
            }
            first = false;
            (&stream).write_all(&got).unwrap();
            notes.release();
        }
    });
    let (code, out, err) = spira_config::process::with_fresh(|| {
        crate::client::forward_with(
            path.to_str().unwrap(),
            &["content", "note", "sp-a", "x", "--writer", "bead.sh"].map(String::from),
            None,
        )
    })
    .expect("the fixture resolves");
    assert_eq!(code, 0, "{out}{err}");
    let ids = ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 2, "cut once, then re-sent: {ids:?}");
    assert!(
        ids[0].is_some() && ids[0] == ids[1],
        "both sends carry one request id: {ids:?}"
    );
    assert_eq!(r.notes.mutations().len(), 1, "the write is applied once");
}

#[test_id(tfgnsak)]
#[test]
fn a_test_started_serve_runs_under_the_ceiling_the_complete_fixture_carries() {
    let dir = testkit::TempDir::new("complete-deadline");
    let toml = spira_config::process::fixture_toml(dir.path(), &[]);
    let _env = testkit::env(&[("SPIRA_TOML", Some(toml.to_str().unwrap()))]);
    let read = spira_config::process::fresh(&["SPIRA_LC_REQUEST_DEADLINE_MS".to_string()]).unwrap();
    let got = super::deadlines_from(|k| read.get(k).cloned().ok_or_else(|| format!("{k} missing")))
        .unwrap();
    assert_eq!(got.default, Duration::from_millis(super::MAX_CONFIGURED_MS));
}

#[test_id(tsf6mti)]
#[test]
fn work_outliving_its_deadline_holds_its_runner_and_the_next_call_runs_on_another_thread() {
    let _env = testkit::env_read();
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let out = super::within(Duration::from_millis(20), move || {
        started_tx.send(std::thread::current().id()).unwrap();
        let _ = hold_rx.recv();
    });
    assert!(out.is_err());
    let held = started_rx.recv().unwrap();
    let other = super::within(Duration::from_secs(5), || std::thread::current().id());
    assert_ne!(
        other.expect("answered in time"),
        held,
        "a runner still on abandoned work is not reused"
    );
    drop(hold_tx);
}

#[test_id(tsttgjb)]
#[test]
fn work_that_panics_answers_none_and_the_pool_still_answers() {
    let _env = testkit::env_read();
    assert!(super::within(Duration::from_secs(5), || -> u8 { panic!("work failed") }).is_err());
    assert_eq!(super::within(Duration::from_secs(5), || 7), Ok(7));
}

fn logged_fields(log: &std::path::Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    text.lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .map(|f| (f[1].to_string(), f[4].to_string()))
        .collect()
}

#[test_id(tk1j8ji)]
#[test]
fn a_content_call_cut_at_its_deadline_is_logged_with_its_subcommand_and_the_cut_shape() {
    let dir = testkit::TempDir::new("lc-serve-cut-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let work: super::Work = Arc::new(move |_| {
        let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        crate::callers::Answer::out(0, String::new())
    });
    let door = Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: fifty_ms(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    let got = send(&door, &["content", "list", "--limit", "0"], None);
    assert_eq!(got, (2, "cannot tell: deadline".to_string()));
    assert_eq!(
        logged_fields(&log),
        [("content:list".to_string(), "REQUEST-CUT".to_string())],
        "a cut is logged even under the slow threshold"
    );
    drop(release);
}

#[test_id(t8lv83h)]
#[test]
fn a_journal_call_cut_at_its_deadline_is_logged_with_its_subcommand_and_the_phase_open_at_the_cut()
{
    let dir = testkit::TempDir::new("lc-serve-journal-cut-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (opened, phase_open) = std::sync::mpsc::channel::<()>();
    let opened = Mutex::new(opened);
    let work: super::Work = Arc::new(move |_| {
        let _waiting = state_store::phases::begin(state_store::phases::Phase::WriterWait);
        let _ = opened.lock().unwrap_or_else(|e| e.into_inner()).send(());
        let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        crate::callers::Answer::out(0, String::new())
    });
    let door = Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: fifty_ms(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    let got = send_cut_after(&door, &["journal", "turn", "{}"], None, move || {
        phase_open
            .recv_timeout(Duration::from_secs(5)) // clock-safe: caps a wait for the worker's phase-open signal
            .expect("the work opens its phase");
    });
    assert_eq!(got, (2, "cannot tell: deadline".to_string()));
    assert_eq!(
        logged_fields(&log),
        [(
            "journal:turn@writer_wait".to_string(),
            "REQUEST-CUT".to_string()
        )]
    );
    drop(release);
}

#[test_id(ttrkeum)]
#[test]
fn a_slow_content_call_that_answered_is_logged_as_a_request_naming_both_words_of_a_grouped_subcommand(
) {
    let dir = testkit::TempDir::new("lc-serve-served-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let work: super::Work = Arc::new(|_| crate::callers::Answer::out(0, String::new()));
    let door = super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    };
    for argv in [
        &["content", "dep", "list", "sp-a"][..],
        &["content", "show", "sp-a"],
        &["content", "comments", "sp-abc"],
        &["history", "sp-a"],
    ] {
        let req = super::Request {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            stdin: None,
            caller: Default::default(),
            task: None,
            request_id: None,
        };
        let now = std::time::Instant::now();
        let called = super::call_request(
            req,
            super::Peer {
                pid: None,
                uid: None,
            },
            &door,
            now,
            now,
        );
        super::count_answer(&called, Duration::from_millis(1500));
    }
    let want = [
        "content:dep-list",
        "content:show",
        "content:comments",
        "history",
    ]
    .map(|v| (v.to_string(), "REQUEST".to_string()));
    assert_eq!(
        logged_fields(&log),
        want,
        "a bead id is never part of the name"
    );
}

#[test_id(tcbf03f)]
#[test]
fn a_slow_request_line_says_how_long_it_waited_before_its_work_began() {
    let dir = testkit::TempDir::new("lc-serve-waited-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let work: super::Work = Arc::new(|_| crate::callers::Answer::out(0, String::new()));
    let door = super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    };
    let req = super::Request {
        argv: vec!["list-duties".into()],
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
    };
    let now = std::time::Instant::now();
    let mut called = super::call_request(
        req,
        super::Peer {
            pid: None,
            uid: None,
        },
        &door,
        now,
        now,
    );
    let began = called.began.lock().unwrap().expect("the work ran");
    called.read_at = began - Duration::from_millis(1191);
    super::count_answer(&called, Duration::from_millis(1193));
    let got = std::fs::read_to_string(&log).unwrap();
    assert!(
        got.trim_end().ends_with("\t1193\tREQUEST\twaited_ms=1191"),
        "{got}"
    );
}

fn a_note(id: &str) -> super::Request {
    super::Request {
        argv: ["content", "note", "sp-a", "x", "--writer", "bead.sh"]
            .map(String::from)
            .to_vec(),
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: Some(id.into()),
    }
}

#[test_id(t2weasf)]
#[test]
fn a_resend_waiting_on_its_in_flight_original_records_no_wait_before_work() {
    let dir = testkit::TempDir::new("lc-serve-resend-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (started, started_rx) = std::sync::mpsc::channel::<()>();
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let work: super::Work = Arc::new(move |_| {
        started.send(()).unwrap();
        release_rx.lock().unwrap().recv().unwrap();
        crate::callers::Answer::out(0, String::new())
    });
    let ledger = super::Ledger::new(Duration::from_secs(60));
    let peer = || super::Peer {
        pid: None,
        uid: None,
    };
    let original = super::Door {
        ledger: ledger.clone(),
        work: Arc::clone(&work),
        deadlines: three_seconds(),
        task_reads: None,
        host: crate::control::served::process(),
    };
    let first = std::thread::spawn(move || {
        let now = std::time::Instant::now();
        super::call_request(a_note("r1"), peer(), &original, now, now);
    });
    started_rx.recv().unwrap();
    let resend = super::Door {
        ledger,
        work,
        deadlines: super::super::Deadlines {
            default: Duration::from_millis(20),
            ..three_seconds()
        },
        task_reads: None,
        host: crate::control::served::process(),
    };
    let now = std::time::Instant::now();
    let called = super::call_request(a_note("r1"), peer(), &resend, now, now);
    super::count_answer(&called, Duration::from_millis(1500));
    release.send(()).unwrap();
    first.join().unwrap();
    let got = std::fs::read_to_string(&log).unwrap();
    assert!(
        got.contains("REQUEST-CUT") && !got.contains("waited_ms="),
        "{got}"
    );
}

#[test_id(t9coymp)]
#[test]
fn a_cut_whose_work_never_began_records_its_whole_time_as_waiting() {
    let dir = testkit::TempDir::new("lc-serve-unbegun-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = std::sync::Mutex::new(release_rx);
    let work: super::Work = Arc::new(move |_| {
        let _ = release_rx.lock().unwrap().recv();
        crate::callers::Answer::out(0, String::new())
    });
    let deadlines = super::super::Deadlines {
        default: Duration::from_millis(20),
        ..three_seconds()
    };
    let door = super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines,
        task_reads: None,
        host: crate::control::served::process(),
    };
    let req = super::Request {
        argv: vec!["list-duties".into()],
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
    };
    let now = std::time::Instant::now();
    let called = super::call_request(
        req,
        super::Peer {
            pid: None,
            uid: None,
        },
        &door,
        now,
        now,
    );
    *called.began.lock().unwrap() = None;
    super::count_answer(&called, Duration::from_millis(1000));
    drop(release);
    let got = std::fs::read_to_string(&log).unwrap();
    assert!(
        got.trim_end()
            .ends_with("\t1000\tREQUEST-CUT\twaited_ms=1000"),
        "{got}"
    );
}

#[test_id(tewhjup)]
#[test]
fn work_that_panics_is_not_logged_as_cut_at_its_deadline() {
    let dir = testkit::TempDir::new("lc-serve-panic-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let work: super::Work = Arc::new(|_| panic!("work failed"));
    let door = Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: super::super::Deadlines::of(Duration::from_secs(3600)),
        task_reads: None,
        host: crate::control::served::process(),
    });
    for request_id in [None, Some("req-panic")] {
        send_cut_after(
            &door,
            &["content", "label", "add", "sp-a", "x"],
            request_id,
            || crate::slow::set_threshold_ms(0),
        );
    }
    let uncut = ("content:label-add".to_string(), "REQUEST".to_string());
    assert_eq!(logged_fields(&log), [uncut.clone(), uncut]);
}

#[test_id(tuoucbj)]
#[test]
fn every_content_read_may_end_at_its_deadline_and_no_write_may() {
    let _env = testkit::env_read();
    let reads = |said: &str| only_reads(&said.split(' ').map(str::to_string).collect::<Vec<_>>());
    for said in [
        "list --state READY",
        "content list --changed-after x",
        "content comments sp-a",
        "content gate list",
        "content ref x",
        "content recall k",
        "content kv get k",
        "content config get types.custom",
        "content dep list sp-a",
    ] {
        assert!(reads(said), "{said}");
    }
    for said in [
        "content comments add sp-a word",
        "content kv set k v",
        "content label add sp-a l",
        "content update sp-a --add-label l",
        "content close sp-a",
        "event bead sp-a",
        "hold sp-a",
    ] {
        assert!(!reads(said), "{said}");
    }
}

/// A reader session whose first statement fails at once, as one does on reaching its limit, and records that limit.
struct Stalling {
    stalled: Stalled,
    limit: Option<std::time::Instant>,
}

/// The limit the failed statement was under; unset until a statement has failed.
type Stalled = Arc<std::sync::OnceLock<Option<std::time::Instant>>>;

impl crate::db::Session for Stalling {
    fn exec(&mut self, _: &str) -> Result<Vec<Vec<serde_json::Value>>, crate::db::ScriptFailure> {
        if self.stalled.set(self.limit).is_ok() {
            return Err(crate::db::ScriptFailure::CannotTell(
                crate::db::DEADLINE_MESSAGE.to_string(),
            ));
        }
        Ok(vec![Vec::new()])
    }
    fn limit(&mut self, until: Option<std::time::Instant>) -> bool {
        self.limit = until;
        true
    }
    fn idle_too_long(&self) -> bool {
        false
    }
    fn ping(&mut self) -> bool {
        true
    }
}

struct OneSession(Arc<crate::db::Sessions<Stalling>>, Stalled);

impl crate::content_sql::Sql for OneSession {
    fn rows(&self, sql: &str) -> Result<Vec<serde_json::Value>, crate::content_sql::Failure> {
        let open = || {
            Ok(Stalling {
                stalled: Arc::clone(&self.1),
                limit: None,
            })
        };
        match self.0.run(open, sql) {
            Ok(mut sets) => Ok(sets.pop().unwrap_or_default()),
            Err(_) => Err(crate::content_sql::Failure::Store(
                "the statement was not answered".into(),
            )),
        }
    }
}

fn door_cut_at(work: super::Work, default: Duration) -> Arc<super::Door> {
    Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: super::Deadlines::of(default),
        task_reads: None,
        host: crate::control::served::process(),
    })
}

/// The plan reader over one session.
fn stalling_plan_work() -> (super::Work, Stalled, Arc<crate::db::Sessions<Stalling>>) {
    let stalled = Stalled::default();
    let sessions = Arc::new(crate::db::Sessions::new(1));
    let conn = OneSession(Arc::clone(&sessions), Arc::clone(&stalled));
    let held: crate::plan::HeldAnswers = Mutex::new((None, Default::default()));
    let work: super::Work = Arc::new(move |req| {
        match crate::plan::answer_with(
            &req.argv[1..],
            &conn,
            "`db`",
            None,
            std::time::Instant::now(),
            &held,
        ) {
            Ok(v) => crate::callers::Answer::out(0, v.to_string()),
            Err(e) => crate::callers::Answer::out(2, e),
        }
    });
    (work, stalled, sessions)
}

const PLAN_EDGES: &[&str] = &["plan", "edges", "--ids", "sp-a"];
const NO_EDGES: &str = r#"{"watermark":null,"edges":[]}"#;

#[test_id(tzjqbtu)]
#[test]
fn a_plan_read_cut_at_its_deadline_gives_its_session_to_the_next_plan_read() {
    let _env = testkit::env_read();
    let (work, stalled, sessions) = stalling_plan_work();
    // Never reached: the session stands in for the cut, so no scheduling delay can move it.
    let deadline = Duration::from_secs(600);
    let door = door_cut_at(work, deadline);
    let before = std::time::Instant::now(); // clock-safe: brackets the instant the request is received
    assert_eq!(send(&door, PLAN_EDGES, Some("req-1")).0, 2);
    let after = std::time::Instant::now(); // clock-safe: as above
    let limit = stalled
        .get()
        .expect("the read reached the session")
        .expect("the statement was given a limit");
    assert!(
        (before + deadline..=after + deadline).contains(&limit),
        "the statement ends at its request's deadline"
    );
    assert!(
        sessions.place_free_by(after),
        "the cut statement's place is free"
    );
    assert_eq!(
        send(&door, PLAN_EDGES, Some("req-2")),
        (0, NO_EDGES.to_string())
    );
}

#[test_id(tm2z5ow)]
#[test]
fn a_cut_plan_read_sent_again_under_its_request_id_runs_again() {
    let _env = testkit::env_read();
    let (entered, entered_rx) = std::sync::mpsc::channel();
    let (_release, release) = std::sync::mpsc::channel::<()>();
    let release = Mutex::new(release);
    let runs = std::sync::atomic::AtomicUsize::new(0);
    let work: super::Work = Arc::new(move |_| {
        let run = runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if run == 0 {
            let _ = entered.send(());
            let held = release.lock().unwrap_or_else(|e| e.into_inner());
            let _ = held.recv_timeout(Duration::from_secs(5)); // clock-safe: caps the hold
        }
        crate::callers::Answer::out(0, run.to_string())
    });
    let cut = door_cut_at(Arc::clone(&work), Duration::from_millis(10));
    let patient = Arc::new(super::Door {
        ledger: cut.ledger.clone(),
        work,
        deadlines: super::Deadlines::of(Duration::from_secs(600)),
        task_reads: None,
        host: crate::control::served::process(),
    });
    let (code, _) = send_cut_after(&cut, PLAN_EDGES, Some("req-1"), move || {
        let _ = entered_rx.recv_timeout(Duration::from_secs(5)); // clock-safe: caps the wait for the work
    });
    assert_eq!(code, 2, "the held read is cut");
    assert_eq!(
        send(&patient, PLAN_EDGES, Some("req-1")),
        (0, "1".to_string()),
        "neither queued behind the first send nor given its answer"
    );
}

#[test_id(tc18z7g)]
#[test]
fn every_plan_read_may_end_at_its_deadline_and_the_stamp_may_not() {
    let _env = testkit::env_read();
    let reads = |said: &str| only_reads(&said.split(' ').map(str::to_string).collect::<Vec<_>>());
    for said in [
        "plan items --ids sp-a",
        "plan edges --ids sp-a --dependents",
        "plan children --ids sp-a",
        "plan watermark",
        "plan inflow --window-secs 60",
        "plan repo-labels --valid a",
        "plan schema",
    ] {
        assert!(reads(said), "{said}");
    }
    for said in ["plan stamp", "plan", "plan unheard-of"] {
        assert!(!reads(said), "{said}");
    }
}

#[test_id(t6zi7b3)]
#[test]
fn a_content_read_a_client_does_not_call_a_read_runs_each_time_it_is_sent_under_one_id() {
    let _env = testkit::env_read();
    let runs = std::sync::atomic::AtomicUsize::new(0);
    let work: super::Work = Arc::new(move |_| {
        crate::callers::Answer::out(
            0,
            runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                .to_string(),
        )
    });
    let door = door_of(work);
    let argv = ["content", "comments", "sp-a"];
    assert_eq!(send(&door, &argv, Some("req-1")), (0, "0".to_string()));
    assert_eq!(
        send(&door, &argv, Some("req-1")),
        (0, "1".to_string()),
        "a read is never answered from the ledger"
    );
}

#[test_id(t62tm13)]
#[test]
fn a_read_that_gives_up_at_its_deadline_before_the_cut_is_answered_as_the_cut() {
    let _env = testkit::env_read();
    let gave_up = || crate::callers::Answer {
        code: crate::CANNOT_TELL,
        stderr: "spira-lc content: cannot tell: CannotTell(\"deadline\")\n".to_string(),
        ..Default::default()
    };
    assert_eq!(
        super::cut_if_given_up(gave_up(), true, true).map(|a| a.code),
        Err(super::NoAnswer::Timeout),
        "a read's cannot-tell at its deadline is the cut"
    );
    assert!(
        super::cut_if_given_up(gave_up(), true, false).is_ok(),
        "before the deadline it is the store's answer"
    );
    assert!(
        super::cut_if_given_up(gave_up(), false, true).is_ok(),
        "a write's cannot-tell may have applied"
    );
    let answered = crate::callers::Answer::out(0, "row".to_string());
    assert!(
        super::cut_if_given_up(answered, true, true).is_ok(),
        "an answer that arrived is taken"
    );
}

/// An observer that parks the request where `parks` says, its signal and its release.
fn parking(
    parks: impl Fn(&str) -> bool + Send + Sync + 'static,
) -> (
    state_store::phases::Observer,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (reached, at_step) = std::sync::mpsc::channel::<()>();
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let observer: state_store::phases::Observer = Box::new(move |name| {
        if parks(name) {
            let _ = reached.send(());
            let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        }
    });
    (observer, at_step, release)
}

fn entered(at_step: &std::sync::mpsc::Receiver<()>) {
    at_step
        .recv_timeout(Duration::from_secs(5)) // clock-safe: caps a wait for the step's signal
        .expect("the request never reached the step it is held in");
}

/// The served door's log line for one `event` write cut while it is parked where `parks` says.
fn line_cut_at(
    parks: impl Fn(&str) -> bool + Send + Sync + 'static,
    argv: &[String],
    work: super::Work,
) -> String {
    let dir = testkit::TempDir::new("lc-serve-step-line");
    let log = dir.join("slow.log");
    let toml = spira_config::process::fixture_toml(dir.path(), &[]);
    let _env = testkit::env(&[
        (spira_config::process::TOML_ENV, toml.to_str()),
        ("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap())),
    ]);
    let (observer, at_step, release) = parking(parks);
    let door = door_cut_at(work, Duration::from_millis(50));
    let receipt = move || {
        super::super::STEP_HOLD.with(|h| *h.borrow_mut() = Some(observer));
        super::super::DEADLINE_HOLD
            .with(|h| *h.borrow_mut() = Some(Box::new(move || entered(&at_step))));
        held_receipt()
    };
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let got = send_held(&door, None, &argv, None, Some("req-step"), receipt);
    drop(release);
    assert_eq!(got, (2, "cannot tell: deadline".to_string()));
    std::fs::read_to_string(&log).unwrap()
}

/// The verb of the one line [`line_cut_at`] logs.
fn verb_cut_in(step: &'static str, argv: &[String], work: super::Work) -> String {
    verb_cut_at(move |name| name == step, argv, work)
}

fn verb_cut_at(
    parks: impl Fn(&str) -> bool + Send + Sync + 'static,
    argv: &[String],
    work: super::Work,
) -> String {
    let line = line_cut_at(parks, argv, work);
    let fields: Vec<&str> = line.trim_end().split('\t').collect();
    assert_eq!(fields[4], "REQUEST-CUT", "{line}");
    fields[1].to_string()
}

type MemStore = crate::control::store::Store<state_store::MemBackend>;

fn mem_store() -> Arc<MemStore> {
    use state_store::{Config, Contract, MemBackend, Ports};
    let contract = Contract::open(
        MemBackend::new(),
        Ports::virtual_clock(&runtime::ports::VirtualClock::new(STEP_AT as u64 * 1_000)),
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    Arc::new(crate::control::store::Store::new(contract, 1_000))
}

const STEP_AT: i64 = 1_767_225_600;

fn event_argv(expect: &str, version: u64, kind: &str) -> Vec<String> {
    [
        "event",
        "bead",
        "sp-a",
        "--expect",
        expect,
        "--version",
        &version.to_string(),
        "--actor",
        "t",
        "--kind",
        kind,
    ]
    .map(String::from)
    .to_vec()
}

const CLAIM: &str = r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#;

fn drop_kind() -> String {
    serde_json::to_string(&lifecycle::bead::BeadEventKind::Drop {
        reason: lifecycle::reason::DropReason::Unwanted,
    })
    .unwrap()
}

fn submit_kind() -> String {
    format!(r#"{{"Submit":{{"tip":"{}"}}}}"#, "1".repeat(40))
}

/// `store` holding `sp-a` after `history`, and the work that serves a request from it.
fn store_work_on(store: Arc<MemStore>, history: &[Vec<String>]) -> super::Work {
    let run = |argv: &[&str]| lc(&store, argv, STEP_AT);
    run(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    for argv in history {
        run(&argv.iter().map(String::as_str).collect::<Vec<_>>());
    }
    Arc::new(move |req| {
        let no_run_dir = || Err("no run dir here".to_string());
        let (code, out) = crate::control::served::dispatch_on(
            &store,
            &req.argv,
            &no_run_dir,
            &crate::control::served::Wall,
        )
        .expect("a store verb");
        crate::callers::Answer::out(code, out)
    })
}

fn store_work(history: &[Vec<String>]) -> super::Work {
    store_work_on(mem_store(), history)
}

fn claimed() -> super::Work {
    store_work(&[event_argv("READY", 0, CLAIM)])
}

fn ready() -> super::Work {
    store_work(&[])
}

#[test_id(ti9sbou)]
#[test]
fn a_cut_before_a_runner_has_taken_up_the_work_says_it_was_queued() {
    let got = verb_cut_in("queued", &event_argv("READY", 0, CLAIM), ready());
    assert_eq!(got, "event@queued");
}

#[test_id(tqfouok)]
#[test]
fn a_cut_before_the_verb_reaches_the_store_says_it_was_dispatching() {
    let got = verb_cut_in("dispatch", &event_argv("READY", 0, CLAIM), ready());
    assert_eq!(got, "event@dispatch");
}

#[test_id(tcdn5qn)]
#[test]
fn a_cut_while_the_store_path_is_resolved_and_the_store_opened_says_open_store() {
    let work: super::Work = Arc::new(|req| {
        let (code, out) =
            crate::control::served::dispatch(&crate::control::served::process(), &req.argv)
                .expect("a store verb");
        crate::callers::Answer::out(code, out)
    });
    let got = verb_cut_in("open_store", &event_argv("READY", 0, CLAIM), work);
    assert_eq!(got, "event@open_store");
}

#[test_id(tsv59ns)]
#[test]
fn a_cut_while_the_record_is_read_and_the_event_judged_says_judge() {
    let got = verb_cut_in("judge", &event_argv("READY", 0, CLAIM), ready());
    assert_eq!(got, "event@judge");
}

#[test_id(t8rh5sq)]
#[test]
fn a_cut_while_the_txn_is_built_and_planned_says_txn() {
    let got = verb_cut_in("txn", &event_argv("WORKING", 1, &submit_kind()), claimed());
    assert_eq!(got, "event@txn");
}

#[test_id(thbcyp5)]
#[test]
fn a_cut_after_the_commit_and_before_the_txn_returns_says_after_commit() {
    let got = verb_cut_in(
        "after_commit",
        &event_argv("WORKING", 1, &submit_kind()),
        claimed(),
    );
    assert_eq!(got, "event@after_commit");
}

#[test_id(thk484d)]
#[test]
fn a_cut_while_the_applied_event_is_published_says_publish() {
    let got = verb_cut_in(
        "publish",
        &event_argv("WORKING", 1, &submit_kind()),
        claimed(),
    );
    assert_eq!(got, "event@publish");
}

#[test_id(toxzwrw)]
#[test]
fn a_cut_while_the_written_record_is_read_back_says_reread() {
    let got = verb_cut_in(
        "reread",
        &event_argv("WORKING", 1, &submit_kind()),
        claimed(),
    );
    assert_eq!(got, "event@reread");
}

#[test_id(tlegskf)]
#[test]
fn a_cut_while_the_claim_lock_is_given_back_says_release_lock() {
    let got = verb_cut_in(
        "release_lock",
        &event_argv("WORKING", 1, &submit_kind()),
        claimed(),
    );
    assert_eq!(got, "event@release_lock");
}

#[test_id(talqubx)]
#[test]
fn a_cut_while_a_claims_attempt_is_bound_says_bind_attempt() {
    let mut argv = event_argv("READY", 0, CLAIM);
    argv.extend(["--attempt".to_string(), "attempt-1".to_string()]);
    let got = verb_cut_in("bind_attempt", &argv, ready());
    assert_eq!(got, "event@bind_attempt");
}

#[test_id(tib4w0f)]
#[test]
fn a_cut_while_stacked_dependents_are_withdrawn_says_withdraw_dependents() {
    let work = store_work(&[
        event_argv("READY", 0, CLAIM),
        event_argv("WORKING", 1, &submit_kind()),
    ]);
    let got = verb_cut_in(
        "withdraw_dependents",
        &event_argv("SUBMITTED", 2, &drop_kind()),
        work,
    );
    assert_eq!(got, "event@withdraw_dependents");
}

#[test_id(t0pp7f3)]
#[test]
fn a_cut_after_the_work_answered_and_before_the_answer_is_received_says_deliver() {
    let got = verb_cut_in("deliver", &event_argv("READY", 0, CLAIM), ready());
    assert_eq!(got, "event@deliver");
}

#[test_id(tnmq0wi)]
#[test]
fn a_cut_waiting_for_the_writer_still_names_its_holder_and_its_wait() {
    let dir = testkit::TempDir::new("lc-serve-writer-wait-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let stamp = {
        let _holder = state_store::phases::holder_scoped("sqlite-drain", "");
        state_store::phases::writer_taken(Arc::new(state_store::MonotonicClock::new()))
    };
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let (opened, phase_open) = std::sync::mpsc::channel::<()>();
    let opened = Mutex::new(opened);
    let work: super::Work = Arc::new(move |_| {
        let _waiting = state_store::phases::begin(state_store::phases::Phase::WriterWait);
        let _ = opened.lock().unwrap_or_else(|e| e.into_inner()).send(());
        let _ = held.lock().unwrap_or_else(|e| e.into_inner()).recv();
        crate::callers::Answer::out(0, String::new())
    });
    let argv = event_argv("READY", 0, CLAIM);
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let got = send_cut_after(
        &door_cut_at(work, Duration::from_millis(50)),
        &argv,
        Some("req-writer"),
        move || {
            phase_open
                .recv_timeout(Duration::from_secs(5)) // clock-safe: caps a wait for the worker's phase-open signal
                .expect("the work opens its phase");
        },
    );
    drop(release);
    state_store::phases::writer_released(&stamp);
    assert_eq!(got, (2, "cannot tell: deadline".to_string()));
    let line = std::fs::read_to_string(&log).unwrap();
    assert!(
        line.contains("\tevent@writer_wait\t")
            && line.contains("\tREQUEST-CUT\theld_by=sqlite-drain\theld_by_caller=-\theld_ms=")
            && line.contains("\twaited_ms="),
        "{line}"
    );
}

#[test_id(tydwzs5)]
#[test]
fn a_cut_while_a_lost_compare_is_read_back_says_reread_not_publish() {
    let store = mem_store();
    let work = store_work_on(Arc::clone(&store), &[event_argv("READY", 0, CLAIM)]);
    let beaten = std::sync::atomic::AtomicBool::new(false);
    let parks = move |name: &str| {
        if name == "txn" && !beaten.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                let argv = event_argv("WORKING", 1, &drop_kind());
                lc(
                    &store,
                    &argv.iter().map(String::as_str).collect::<Vec<_>>(),
                    STEP_AT,
                );
            })
            .join()
            .expect("the other writer wins");
        }
        name == "reread"
    };
    let got = verb_cut_at(parks, &event_argv("WORKING", 1, &submit_kind()), work);
    assert_eq!(got, "event@reread");
}

#[test_id(tuwd6zj)]
#[test]
fn a_runner_that_takes_the_work_up_after_the_limit_is_still_cut_at_its_step() {
    let late = |name: &str| {
        if name == "queued" {
            std::thread::sleep(Duration::from_millis(60)); // clock-safe: outlasts the 50 ms limit
        }
        name == "reread"
    };
    let got = verb_cut_at(late, &event_argv("READY", 0, CLAIM), ready());
    assert_eq!(got, "event@reread");
}

#[test_id(t13apvl)]
#[test]
fn a_cut_while_a_claim_is_told_to_the_bridge_says_publish() {
    let store = mem_store();
    let (outbox, _published) = crate::control::bridge::Outbox::captured();
    store.set_bridge(outbox);
    let work = store_work_on(store, &[]);
    let entries = std::sync::atomic::AtomicUsize::new(0);
    let second = move |name: &str| {
        name == "publish" && entries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1
    };
    let got = verb_cut_at(second, &event_argv("READY", 0, CLAIM), work);
    assert_eq!(got, "event@publish");
}

/// The line of a re-send cut while `work`, the original's, is parked where `parks` says.
fn resent_line(parks: impl Fn(&str) -> bool + Send + Sync + 'static, work: super::Work) -> String {
    let dir = testkit::TempDir::new("lc-serve-resent-step-line");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let (observer, at_step, release) = parking(parks);
    let ledger = super::Ledger::new(Duration::from_secs(60));
    let door = |default| super::Door {
        ledger: ledger.clone(),
        work: Arc::clone(&work),
        deadlines: super::super::Deadlines {
            default,
            ..three_seconds()
        },
        task_reads: None,
        host: crate::control::served::process(),
    };
    let write = || super::Request {
        argv: event_argv("READY", 0, CLAIM),
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: Some("req-resent".into()),
    };
    let peer = || super::Peer {
        pid: None,
        uid: None,
    };
    let original = door(Duration::from_secs(3));
    let first_write = write();
    let first = std::thread::spawn(move || {
        super::super::STEP_HOLD.with(|h| *h.borrow_mut() = Some(observer));
        super::call_request(
            first_write,
            peer(),
            &original,
            held_receipt(),
            std::time::Instant::now(),
        );
    });
    entered(&at_step);
    let now = std::time::Instant::now();
    let resend = door(Duration::from_millis(20));
    let called = super::call_request(write(), peer(), &resend, now, now);
    super::count_answer(&called, Duration::from_millis(1500));
    drop(release);
    first.join().unwrap();
    std::fs::read_to_string(&log).unwrap()
}

#[test_id(tqr1b5p)]
#[test]
fn a_resend_cut_waiting_on_its_original_names_the_step_the_original_is_in() {
    let got = resent_line(|name| name == "judge", ready());
    assert!(
        got.contains("\tevent@judge\t") && !got.contains("waited_ms="),
        "{got}"
    );
}

#[test_id(txgs9mq)]
#[test]
fn a_resend_cut_while_its_original_waits_for_the_writer_names_the_holder() {
    let stamp = {
        let _holder = state_store::phases::holder_scoped("sqlite-drain", "");
        state_store::phases::writer_taken(Arc::new(state_store::MonotonicClock::new()))
    };
    let work: super::Work = Arc::new(|_| {
        let _waiting = state_store::phases::begin(state_store::phases::Phase::WriterWait);
        state_store::phases::step("waiting");
        crate::callers::Answer::out(0, String::new())
    });
    let got = resent_line(|name| name == "waiting", work);
    state_store::phases::writer_released(&stamp);
    assert!(
        got.contains("\tevent@writer_wait\t") && got.contains("\theld_by=sqlite-drain\t"),
        "{got}"
    );
}
