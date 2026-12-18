use super::*;

#[test_id(tq5yuhc)]
#[test]
fn a_served_request_writes_one_span_and_a_dead_sink_changes_nothing() {
    let _env = testkit::env_read();
    let spans = Spans::new();
    let req = "[\"no-such-verb\"]\n";
    let (reply, code) = ask(Some(&spans.sink), req);
    let got = spans.received();
    assert_eq!(got.len(), 1, "exactly one span per request");
    let span = &got[0];
    assert_eq!(span.name, "no-such-verb");
    let body_len = reply.split_once('\n').unwrap().1.len() as i64;
    assert!(
        span.attributes
            .iter()
            .any(|a| a.key == "spira.queue_wait_us"),
        "queue wait is recorded on every span"
    );
    let answered = span
        .attributes
        .iter()
        .find(|a| a.key == "spira.answer_us")
        .expect("the answer time is recorded on a served request");
    let us = |a: &opentelemetry_proto::tonic::common::v1::KeyValue| match a
        .value
        .as_ref()
        .and_then(|v| v.value.as_ref())
    {
        Some(opentelemetry_proto::tonic::common::v1::any_value::Value::IntValue(n)) => *n as u64,
        other => panic!("{other:?}"),
    };
    assert!(
        us(answered) <= (span.end_time_unix_nano - span.start_time_unix_nano) / 1000,
        "the answer is written before the span ends"
    );
    let size = span
        .attributes
        .iter()
        .find(|a| a.key == "rpc.response.size")
        .unwrap();
    assert_eq!(
        format!("{:?}", size.value),
        format!("Some(AnyValue {{ value: Some(IntValue({body_len})) }})")
    );

    let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = gone.local_addr().unwrap().to_string();
    drop(gone);
    let dead = spira_otel::Sink::buffered(&addr, "spira-lc");
    let (reply2, code2) = ask(Some(&dead), req);
    assert_eq!(
        (reply2, code2),
        (reply, code),
        "a failing sink leaves the reply and exit code unchanged"
    );
    dead.flush();
    assert_eq!(dead.dropped_here(), 1);
}

/// A sink pushing to its own fixture Collector.
struct Spans {
    collector: spira_otel::fixture::Collector,
    sink: spira_otel::Sink,
}

impl Spans {
    fn new() -> Spans {
        let collector = spira_otel::fixture::Collector::start();
        let sink = spira_otel::Sink::buffered(collector.addr(), "spira-lc");
        Spans { collector, sink }
    }

    fn received(&self) -> Vec<opentelemetry_proto::tonic::trace::v1::Span> {
        self.sink.flush();
        self.collector.spans()
    }
}

fn span_of(
    snapshot: &state_store::phases::Snapshot,
) -> opentelemetry_proto::tonic::trace::v1::Span {
    let now = std::time::SystemTime::now();
    let call = spira_otel::Call {
        method: "renew",
        caller: "-",
        request_size: 1,
        response_size: 1,
        exit_code: 0,
        start: now,
        end: now,
        queue_wait: std::time::Duration::ZERO,
        before_work: std::time::Duration::ZERO,
        answer_wait: std::time::Duration::ZERO,
        after_answer: std::time::Duration::ZERO,
        after_steps: &[],
        cut: false,
        answered: None,
        cut_at: None,
        phases: &snapshot.phases,
        commits_us: &snapshot.commits_us,
        reads: snapshot.reads,
        read_max_us: snapshot.read_max_us,
        reads_ended: snapshot.reads_ended,
        reads_overran: snapshot.reads_overran,
        open_phase: snapshot.open,
        content_queries: snapshot.content_queries,
        content_query_max_us: snapshot.content_query_max_us,
        content_query_max_shape: &snapshot.content_query_max_shape,
        task: None,
        children: snapshot.children,
        programs: &snapshot.programs,
        subverb: None,
        turn_tasks: None,
    };
    spira_otel::span_request("spira-lc", &call).resource_spans[0].scope_spans[0].spans[0].clone()
}

#[test_id(t0nfoaq)]
#[test]
fn a_span_from_a_recorder_with_two_commits_names_both() {
    let _env = testkit::env_read();
    use state_store::phases::{self, Phase};
    let rec = std::sync::Arc::new(phases::Recorder::default());
    phases::track(rec.clone());
    phases::time(Phase::Commit, || ());
    phases::time(Phase::Commit, || ());
    phases::time(Phase::Read, || ());
    phases::record_read(std::time::Duration::from_micros(70), phases::ReadEnd::Ended);
    phases::record_read(
        std::time::Duration::from_micros(9),
        phases::ReadEnd::Overran,
    );
    std::mem::forget(phases::begin(Phase::WriterWait));
    phases::untrack();
    let span = span_of(&rec.snapshot());
    let attr = |k: &str| {
        span.attributes
            .iter()
            .find(|a| a.key == k)
            .and_then(|a| a.value.clone())
            .and_then(|v| v.value)
    };
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    assert!(matches!(
        attr("spira.store.commits"),
        Some(Value::IntValue(2))
    ));
    assert!(matches!(
        attr("spira.store.reads"),
        Some(Value::IntValue(1))
    ));
    assert!(matches!(
        attr("spira.store.read_max_us"),
        Some(Value::IntValue(70))
    ));
    assert!(matches!(
        attr("spira.store.reads_ended"),
        Some(Value::IntValue(1))
    ));
    assert!(matches!(
        attr("spira.store.reads_overran"),
        Some(Value::IntValue(1))
    ));
    assert!(
        matches!(attr("spira.phase.commits_us"), Some(Value::ArrayValue(a)) if a.values.len() == 2)
    );
    assert!(attr("spira.phase.commit_us").is_some() && attr("spira.phase.read_us").is_some());
    assert!(matches!(attr("spira.phase.open"), Some(Value::StringValue(s)) if s == "writer_wait"));
    assert!(attr("spira.queue_wait_us").is_some());
}

#[test_id(tzac7dh)]
#[test]
fn a_span_names_its_children_and_content_queries() {
    let _env = testkit::env_read();
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use state_store::phases::{self, Phase};
    let rec = std::sync::Arc::new(phases::Recorder::default());
    phases::track(rec.clone());
    phases::child("bd", || ());
    phases::time(Phase::ContentQuery, || ());
    phases::time(Phase::ContentQuery, || ());
    phases::time(Phase::ContentWait, || ());
    phases::untrack();
    let span = span_of(&rec.snapshot());
    let attr = |k: &str| {
        span.attributes
            .iter()
            .find(|a| a.key == k)
            .and_then(|a| a.value.clone())
            .and_then(|v| v.value)
    };
    assert!(matches!(attr("spira.children"), Some(Value::IntValue(1))));
    assert!(matches!(attr("spira.children.programs"), Some(Value::StringValue(s)) if s == "bd"));
    assert!(matches!(
        attr("spira.content.queries"),
        Some(Value::IntValue(2))
    ));
    for k in [
        "spira.phase.child_us",
        "spira.phase.content_query_us",
        "spira.phase.content_wait_us",
    ] {
        assert!(attr(k).is_some(), "{k}");
    }
}

#[test_id(t9gpgjg)]
#[test]
fn a_span_names_its_longest_content_statement() {
    let _env = testkit::env_read();
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use state_store::phases::{self, Phase};
    let rec = std::sync::Arc::new(phases::Recorder::default());
    phases::track(rec.clone());
    phases::time(Phase::ContentQuery, || ());
    phases::record_content_statement(std::time::Duration::from_micros(40), || "SELECT 1".into());
    phases::record_content_statement(std::time::Duration::from_micros(900), || {
        "SELECT a FROM t WHERE label = ?".into()
    });
    phases::record_content_statement(std::time::Duration::from_micros(10), || "SELECT 2".into());
    phases::untrack();
    let span = span_of(&rec.snapshot());
    let attr = |k: &str| {
        span.attributes
            .iter()
            .find(|a| a.key == k)
            .and_then(|a| a.value.clone())
            .and_then(|v| v.value)
    };
    assert!(matches!(
        attr("spira.content.query_max_us"),
        Some(Value::IntValue(900))
    ));
    assert!(
        matches!(attr("spira.content.query_max_shape"), Some(Value::StringValue(s)) if s.contains("WHERE label"))
    );
}

#[test_id(td40q2j)]
#[test]
fn a_request_that_names_its_task_carries_it_on_the_span() {
    let _env = testkit::env_read();
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let spans = Spans::new();
    ask(
        Some(&spans.sink),
        "{\"argv\":[\"no-such-verb\"],\"task\":\"t\"}\n",
    );
    ask(Some(&spans.sink), "[\"no-such-verb\"]\n");
    let spans = spans.received();
    let task = |i: usize| {
        spans[i]
            .attributes
            .iter()
            .find(|a| a.key == "spira.task")
            .and_then(|a| a.value.clone())
            .and_then(|v| v.value)
    };
    assert!(matches!(task(0), Some(Value::StringValue(s)) if s == "t"));
    assert!(task(1).is_none());
}

#[test_id(tkmj6qp)]
#[test]
fn the_subverb_is_a_plain_second_word_and_never_an_id_or_free_text() {
    let _env = testkit::env_read();
    let argv = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        super::subverb_of(&argv(&[
            "content", "note", "sp-a", "x", "--writer", "bead.sh"
        ])),
        Some("note")
    );
    assert_eq!(super::subverb_of(&argv(&["history", "sp-a1b2"])), None);
    assert_eq!(super::subverb_of(&argv(&["content", "Free text"])), None);
    assert_eq!(super::subverb_of(&argv(&["content"])), None);
}

#[test_id(tmmn47y)]
#[test]
fn a_request_cut_at_its_deadline_leaves_the_phase_it_was_in_on_the_recorder() {
    let _env = testkit::env_read();
    use state_store::phases::{begin, track_scoped, Phase, Recorder};
    use std::{sync::Arc, time::Duration};
    let rec = Arc::new(Recorder::default());
    let worker = Arc::clone(&rec);
    let (release, release_rx) = std::sync::mpsc::channel::<()>();
    let out = super::within(Duration::from_millis(30), move || {
        let _tracking = track_scoped(worker);
        let _open = begin(Phase::WriterWait);
        let _ = release_rx.recv();
    });
    assert!(out.is_err());
    let patience = std::time::Instant::now() + Duration::from_secs(5);
    while rec.snapshot().open.is_none() && std::time::Instant::now() < patience {
        // clock-safe: caps the wait for the worker to open its phase
        std::thread::yield_now();
    }
    assert_eq!(rec.snapshot().open, Some("writer_wait"));
    drop(release);
}

#[test_id(tsu4sm5)]
#[test]
fn the_answer_time_is_taken_before_the_owed_close_settles() {
    let _env = testkit::env_read();
    let (server, _client) = std::os::unix::net::UnixStream::pair().unwrap();
    let ans = super::Answer {
        owed: vec![("sp-d".into(), "why".into())].into(),
        ..Default::default()
    };
    let (read_at, order) = (
        std::time::Instant::now(),
        std::cell::RefCell::new(Vec::new()),
    );
    let mut answered = std::time::Duration::ZERO;
    super::reply_then_settle(
        &server,
        &ans,
        false,
        || {
            answered = read_at.elapsed();
            order.borrow_mut().push("answered");
        },
        &mut |_, _| {
            order.borrow_mut().push("settled");
            Ok(())
        },
    );
    assert_eq!(*order.borrow(), ["answered", "settled"]);
    assert!(
        answered > std::time::Duration::ZERO,
        "the answer time was taken"
    );
}

#[test_id(tupt2tz)]
#[test]
fn a_request_that_touched_no_store_carries_no_phase_attribute() {
    let _env = testkit::env_read();
    let span = span_of(&state_store::phases::Snapshot::default());
    let named: Vec<_> = span
        .attributes
        .iter()
        .map(|a| a.key.as_str())
        .filter(|k| k.starts_with("spira.phase.") || k.starts_with("spira.store."))
        .collect();
    assert!(named.is_empty(), "{named:?}");
    assert!(span
        .attributes
        .iter()
        .any(|a| a.key == "spira.queue_wait_us"));
}

fn span_attr(spans: &Spans, verb: &str, key: &str) -> Option<Option<i64>> {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let span = spans
        .received()
        .into_iter()
        .rfind(|s| s.name == verb)
        .expect("a span for the verb");
    span.attributes.iter().find(|a| a.key == key).map(|a| {
        match a.value.as_ref()?.value.as_ref()? {
            Value::IntValue(n) => Some(*n),
            _ => None,
        }
    })
}

#[test_id(t70wf5b)]
#[test]
fn a_span_records_the_cutoff_only_for_a_call_the_cutoff_abandoned() {
    let _env = testkit::env_read();
    let spans = Spans::new();
    let r = rig(false, three_seconds());
    let _ = send_spanned(&r.door, Some(&spans.sink), &["show", "sp-none"], None, None);
    assert!(
        span_attr(&spans, "show", "spira.answer_us").is_some(),
        "an in-time call records its answer time"
    );
    assert_eq!(
        span_attr(&spans, "show", "spira.deadline_cut_ms"),
        None,
        "an in-time call records no cutoff"
    );

    let parked = rig(true, fifty_ms());
    let cut = send_spanned(
        &parked.door,
        Some(&spans.sink),
        &["content", "note", "sp-a", "x", "--writer", "bead.sh"],
        None,
        None,
    );
    assert_eq!(cut, (2, "cannot tell: deadline".to_string()));
    assert_eq!(
        span_attr(&spans, "content", "spira.deadline_cut_ms"),
        Some(Some(50))
    );
    assert!(span_attr(&spans, "content", "spira.answer_us").is_some());
    parked.notes.release();

    let ledgered = rig(true, fifty_ms());
    let cut = send_spanned(
        &ledgered.door,
        Some(&spans.sink),
        &["content", "note", "sp-b", "y", "--writer", "bead.sh"],
        None,
        Some("req-cut"),
    );
    assert_eq!(cut, (2, "cannot tell: deadline".to_string()));
    assert_eq!(
        span_attr(&spans, "content", "spira.deadline_cut_ms"),
        Some(Some(50)),
        "a write under a request id is cut the same way"
    );
    ledgered.notes.release();
}

fn serve_value(
    span: &opentelemetry_proto::tonic::trace::v1::Span,
    key: &str,
) -> opentelemetry_proto::tonic::common::v1::any_value::Value {
    span.attributes
        .iter()
        .find(|a| a.key == key)
        .unwrap_or_else(|| panic!("{key} is on the span"))
        .value
        .clone()
        .unwrap()
        .value
        .unwrap()
}

#[test_id(t7w6dtq)]
#[test]
fn a_span_cut_at_its_deadline_says_where_its_time_went() {
    let _env = testkit::env_read();
    let sink = Spans::new();
    let waited = Duration::from_millis(200);
    for request_id in [None, Some("req-stages")] {
        cut_of_a_request_received(&sink, waited, request_id);
    }
    let spans = sink.received();
    assert_eq!(spans.len(), 2);
    for span in &spans {
        check_stages(span, waited);
    }
}

/// One write received `ago` before it is served and worked by nothing until it has been answered:
/// the cut and every stage are then decided without a race.
fn cut_of_a_request_received(sink: &Spans, ago: Duration, request_id: Option<&str>) {
    let (release, parked) = std::sync::mpsc::channel::<()>();
    let parked = Mutex::new(parked);
    let work: super::Work = Arc::new(move |_| {
        let _ = parked.lock().unwrap().recv();
        crate::callers::Answer::default()
    });
    let door = Arc::new(super::Door {
        ledger: super::Ledger::new(Duration::from_secs(60)),
        work,
        deadlines: fifty_ms(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    let cut = send_held(
        &door,
        Some(&sink.sink),
        &["content", "note", "sp-a", "x", "--writer", "bead.sh"],
        None,
        request_id,
        move || std::time::Instant::now().checked_sub(ago).unwrap(),
    );
    assert_eq!(cut, (2, "cannot tell: deadline".to_string()));
    drop(release);
}

fn check_stages(span: &opentelemetry_proto::tonic::trace::v1::Span, waited: Duration) {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let us = |k: &str| match serve_value(span, k) {
        Value::IntValue(n) => n as u64,
        other => panic!("{k}: {other:?}"),
    };
    assert_eq!(serve_value(span, "spira.serve.cut"), Value::BoolValue(true));
    assert!(
        us("spira.serve.before_work_us") >= waited.as_micros() as u64,
        "the time before the work is counted from receipt"
    );
    let stages = us("spira.serve.before_work_us")
        + us("spira.serve.answer_wait_us")
        + us("spira.serve.after_answer_us");
    assert!(
        stages <= (span.end_time_unix_nano - span.start_time_unix_nano) / 1000,
        "the stages sit inside the span"
    );
}

const AFTER_STEPS: [&str; 7] = [
    "cut_bookkeeping",
    "rss_log",
    "read_ended",
    "reply_write",
    "count_answer",
    "settle",
    "record_prep",
];

pub(super) fn serve_us(span: &opentelemetry_proto::tonic::trace::v1::Span, key: &str) -> u64 {
    match serve_value(span, key) {
        opentelemetry_proto::tonic::common::v1::any_value::Value::IntValue(n) => n as u64,
        other => panic!("{key}: {other:?}"),
    }
}

fn after_step_us(span: &opentelemetry_proto::tonic::trace::v1::Span, step: &str) -> u64 {
    serve_us(span, &format!("spira.serve.after.{step}_us"))
}

#[test_id(t1vnej4)]
#[test]
fn a_cut_spans_after_answer_steps_add_up_to_the_whole() {
    let _env = testkit::env_read();
    let sink = Spans::new();
    let parked = rig(true, fifty_ms());
    let cut = send_spanned(
        &parked.door,
        Some(&sink.sink),
        &["content", "note", "sp-a", "x", "--writer", "bead.sh"],
        None,
        None,
    );
    assert_eq!(cut, (2, "cannot tell: deadline".to_string()));
    parked.notes.release();
    let spans = sink.received();
    assert_eq!(spans.len(), 1);
    let parts: u64 = AFTER_STEPS
        .iter()
        .map(|step| after_step_us(&spans[0], step))
        .sum();
    let whole = serve_us(&spans[0], "spira.serve.after_answer_us");
    assert!(
        parts.abs_diff(whole) <= 1_000,
        "the steps add up to {parts} of {whole}"
    );
}

#[test_id(t9y16yv)]
#[test]
fn a_step_held_after_the_answer_is_timed_on_its_own_attribute_alone() {
    let _env = testkit::env_read();
    let from = std::time::Instant::now();
    let held = Duration::from_millis(200);
    let ends = [
        ("rss_log", from),
        ("read_ended", from),
        ("reply_write", from),
        ("count_answer", from + held),
        ("settle", from + held),
    ];
    for (step, us) in super::super::tiled(from, ends.into_iter()) {
        assert_eq!(
            us,
            if step == "count_answer" { 200_000 } else { 0 },
            "{step}"
        );
    }
}

#[test_id(t0v9mng)]
#[test]
fn a_call_answered_in_time_writes_cut_false() {
    let _env = testkit::env_read();
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let spans = Spans::new();
    let r = rig(false, three_seconds());
    let _ = send_spanned(&r.door, Some(&spans.sink), &["show", "sp-none"], None, None);
    let mut got = spans.received();
    assert_eq!(got.len(), 1, "one span");
    let span = got.remove(0);
    assert_eq!(
        serve_value(&span, "spira.serve.cut"),
        Value::BoolValue(false)
    );
}

fn head_of(door: &Arc<super::Door>) -> serde_json::Value {
    use std::io::{Read, Write};
    let argv = vec!["list".to_string()];
    let head =
        spira_store::lc_call::request_head(&argv, None, &Default::default(), None, None).unwrap();
    let (client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    (&client).write_all(format!("{head}\n").as_bytes()).unwrap();
    let mut got = String::new();
    std::thread::scope(|scope| {
        scope.spawn(|| super::serve_one(server, None, std::time::Instant::now(), door));
        (&client).read_to_string(&mut got).unwrap();
    });
    serde_json::from_str(got.lines().next().unwrap()).unwrap()
}

fn door_answering(code: i32, ended: Option<state_store::phases::ReadEnd>) -> Arc<super::Door> {
    let work: super::Work = Arc::new(move |_| {
        if let Some(end) = ended {
            state_store::phases::record_read(std::time::Duration::from_millis(150), end);
        }
        crate::callers::Answer {
            code,
            stdout: "cannot tell: list".into(),
            ..Default::default()
        }
    });
    Arc::new(super::Door {
        ledger: super::Ledger::new(std::time::Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    })
}

#[test_id(t8o880r)]
#[test]
fn a_cannot_tell_whose_store_read_was_ended_at_the_limit_says_so_in_its_head() {
    let _env = testkit::env_read();
    use state_store::phases::ReadEnd;
    for end in [ReadEnd::Ended, ReadEnd::Overran] {
        assert_eq!(
            head_of(&door_answering(2, Some(end)))["read_ended"],
            true,
            "{end:?}"
        );
    }
    assert!(
        head_of(&door_answering(2, None))
            .get("read_ended")
            .is_none(),
        "another failure is not marked"
    );
    assert!(
        head_of(&door_answering(2, Some(ReadEnd::Finished)))
            .get("read_ended")
            .is_none(),
        "a read that finished is not marked"
    );
    assert!(
        head_of(&door_answering(0, Some(ReadEnd::Ended)))
            .get("read_ended")
            .is_none(),
        "an answer that applied is not marked"
    );
}

#[test_id(tyvvzq9)]
#[test]
fn a_request_whose_read_a_forced_wal_restart_cut_pages_the_slow_query_log_with_its_verb() {
    use state_store::phases;
    let dir = testkit::TempDir::new("lc-serve-wal-page");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let work: super::Work = Arc::new(|_| {
        let since = phases::forced_stamp();
        drop(phases::forced_reset_scoped());
        phases::record_read(
            std::time::Duration::from_millis(150),
            phases::ReadEnd::Ended,
        );
        phases::record_reset_ended(since, phases::ReadEnd::Ended);
        crate::callers::Answer {
            code: 2,
            stdout: "cannot tell: list".into(),
            ..Default::default()
        }
    });
    let door = Arc::new(super::Door {
        ledger: super::Ledger::new(std::time::Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    head_of(&door);
    let got = std::fs::read_to_string(&log).unwrap();
    let f: Vec<&str> = got
        .lines()
        .find(|l| l.ends_with("WAL-RESET-ENDED"))
        .unwrap_or_else(|| panic!("{got}"))
        .split('\t')
        .collect();
    assert_eq!(f[1], "list", "{got}");
}

#[test_id(tasjkm8)]
#[test]
fn a_request_logs_its_own_verb_and_caller_for_a_query_made_before_any_dispatch() {
    let dir = testkit::TempDir::new("lc-serve-verb-first");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let work: super::Work = Arc::new(|_| {
        crate::slow::record(std::time::Duration::from_millis(5000), "SELECT 1");
        crate::callers::Answer::out(0, String::new())
    });
    let door = super::Door {
        ledger: super::Ledger::new(std::time::Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    };
    let me = std::process::id() as i32;
    for verb in ["list", "show"] {
        let req = super::Request {
            argv: vec![verb.to_string()],
            stdin: None,
            caller: Default::default(),
            task: None,
            request_id: None,
            because: None,
        };
        let now = std::time::Instant::now();
        super::call_request(
            req,
            super::Peer {
                pid: Some(me),
                uid: None,
            },
            &door,
            now,
            now,
        );
    }
    let got = std::fs::read_to_string(&log).unwrap();
    let who = crate::slow::caller_of_pid(me);
    let fields: Vec<(String, String)> = got
        .lines()
        .map(|l| {
            (
                l.split('\t').nth(1).unwrap().to_string(),
                l.split('\t').nth(2).unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        fields,
        [("list".to_string(), who.clone()), ("show".to_string(), who)],
        "{got}"
    );
}

#[test_id(t1oeuy8)]
#[test]
fn a_slow_work_request_names_its_lane_verb_in_the_log_and_on_the_span_and_counts_under_work() {
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    let dir = testkit::TempDir::new("lc-serve-work-lane");
    let log = dir.join("slow.log");
    let _env = testkit::env(&[("SPIRA_SLOW_QUERY_LOG", Some(log.to_str().unwrap()))]);
    let holder = Arc::new(std::sync::Mutex::new(String::new()));
    let seen = Arc::clone(&holder);
    let work: super::Work = Arc::new(move |_| {
        *seen.lock().unwrap() = state_store::phases::holder().0;
        crate::slow::record(std::time::Duration::from_millis(5000), "SELECT 1");
        let since = state_store::phases::forced_stamp();
        drop(state_store::phases::forced_reset_scoped());
        state_store::phases::record_reset_ended(since, state_store::phases::ReadEnd::Ended);
        crate::callers::Answer::out(0, String::new())
    });
    let door = super::Door {
        ledger: super::Ledger::new(std::time::Duration::from_secs(60)),
        work,
        deadlines: test_deadlines(),
        task_reads: None,
        host: crate::control::served::process(),
    };
    // An all-letter bead id passes for a plain word, so it must not be taken for the sub-verb.
    let argv = ["work", "sp-abc", "done"].map(String::from).to_vec();
    let req = super::Request {
        argv,
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
        because: None,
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
    let took = std::time::Duration::from_millis(6535);
    super::count_answer(&called, took);
    let spans = Spans::new();
    super::record_served(Some(&spans.sink), &called, 94, now, took);

    let got = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<(&str, &str)> = got
        .lines()
        .map(|l| (l.split('\t').nth(1).unwrap(), l.split('\t').nth(4).unwrap()))
        .collect();
    assert_eq!(
        lines,
        [
            ("work:done", "SELECT ?"),
            ("work:done", "REQUEST"),
            ("work:done", "WAL-RESET-ENDED")
        ],
        "{got}"
    );
    assert_eq!(
        *holder.lock().unwrap(),
        "work:done",
        "a writer hold is logged under the holder's verb"
    );
    let span = spans.received().remove(0);
    assert_eq!(
        span.name, "work",
        "the method the Collector labels its metrics with is unchanged"
    );
    assert_eq!(
        serve_value(&span, "spira.subverb"),
        Value::StringValue("done".into())
    );
    let stats: serde_json::Value = serde_json::from_str(&crate::slow::stats_json()).unwrap();
    assert!(
        stats["verbs"]["work"].is_object() && stats["verbs"]["work:done"].is_null(),
        "{stats}"
    );
}

#[test_id(tcezk56)]
#[test]
fn the_metrics_pass_pushes_the_dropped_span_count_for_spira_lc() {
    let _env = testkit::env_read();
    let store = spira_otel::fixture::Sink::start();
    let metrics = spira_otel::metrics::MetricsSink::new(
        Some(store.addr()),
        "spira-lc",
        std::time::Duration::from_secs(30),
    );
    let before = spira_otel::dropped();
    super::metrics_pass(&metrics, &mut super::MetricsPushed::default(), None);
    let seen = store.received(std::time::Duration::from_secs(30));
    let dropped = seen
        .iter()
        .find(|s| s.name == "spira_otel_spans_dropped_total")
        .unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!(dropped.label("service"), Some("spira-lc"));
    assert!(
        dropped.value >= before as f64 && dropped.value <= spira_otel::dropped() as f64,
        "the cumulative count: {}",
        dropped.value
    );
}

#[test_id(tx4qwbh)]
#[test]
fn lc_serve_refuses_a_missing_or_empty_collector_endpoint_naming_the_key() {
    let _env = testkit::env_read();
    for read in [
        Err("missing".to_string()),
        Ok(String::new()),
        Ok("  ".to_string()),
    ] {
        let e = super::collector_endpoint(|_| read.clone()).unwrap_err();
        assert!(e.contains("spira.otel_collector_endpoint"), "{e}");
    }
    assert_eq!(
        super::collector_endpoint(|k| Ok(format!("{k}:1"))),
        Ok("SPIRA_OTEL_COLLECTOR_ENDPOINT:1".to_string())
    );
}

#[test_id(tu8xs7c)]
#[test]
fn a_served_journal_turns_span_names_the_tasks_of_its_rows() {
    let _env = testkit::env_read();
    let spans = Spans::new();
    let turn = runtime::journal::Turn {
        state: vec![runtime::journal::StateRow {
            task: "claim-count".into(),
            skey: "carry".into(),
            value: "v".into(),
            at: 1,
        }],
        ..Default::default()
    };
    let argv = [
        "journal".to_string(),
        "turn".to_string(),
        serde_json::to_string(&turn).unwrap(),
    ];
    let _ = send_spanned(
        &door_answering(0, None),
        Some(&spans.sink),
        &argv.iter().map(String::as_str).collect::<Vec<_>>(),
        None,
        None,
    );
    let got = spans.received();
    assert_eq!(got.len(), 1, "one span");
    let span = got[0].clone();
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    assert_eq!(
        serve_value(&span, "spira.turn.tasks"),
        Value::StringValue("claim-count".into())
    );
    assert_eq!(
        serve_value(&span, "spira.subverb"),
        Value::StringValue("turn".into())
    );
}

#[test_id(t6w3iz7)]
#[test]
fn a_cut_requests_span_times_every_phase_open_at_the_cut_not_where_the_abandoned_work_got_to() {
    let _env = testkit::env_read();
    use opentelemetry_proto::tonic::common::v1::any_value::Value;
    use state_store::phases::{begin, Phase};
    use std::sync::{mpsc, Arc, Mutex};
    let (go_on, go_on_rx) = mpsc::channel::<()>();
    let (moved, moved_rx) = mpsc::channel::<()>();
    let (done, done_rx) = mpsc::channel::<()>();
    let held = Mutex::new((go_on_rx, moved, done_rx));
    let work: super::super::Work = Arc::new(move |_| {
        let held = held.lock().unwrap_or_else(|e| e.into_inner());
        let step = begin(Phase::LoopTransitions);
        let read = begin(Phase::Read);
        let _ = held.0.recv();
        drop(read);
        drop(step);
        let _later = begin(Phase::RecordsPage);
        let _ = held.1.send(());
        let _ = held.2.recv();
        crate::callers::Answer::out(0, String::new())
    });
    let deadlines = super::super::Deadlines::of(std::time::Duration::from_millis(500));
    let door = super::super::Door {
        ledger: super::super::Ledger::new(std::time::Duration::from_secs(60)),
        work,
        deadlines,
        task_reads: None,
        host: crate::control::served::process(),
    };
    let req = super::super::Request {
        argv: vec!["publish-section".into(), "lifecycle".into()],
        stdin: None,
        caller: Default::default(),
        task: None,
        request_id: None,
        because: None,
    };
    let now = std::time::Instant::now();
    let called = super::super::call_request(
        req,
        super::super::Peer {
            pid: None,
            uid: None,
        },
        &door,
        now,
        now,
    );
    assert!(called.cut_at.is_some());
    go_on.send(()).unwrap();
    moved_rx.recv().unwrap();

    let spans = Spans::new();
    super::super::record_served(
        Some(&spans.sink),
        &called,
        0,
        now,
        std::time::Duration::ZERO,
    );
    let got = spans.received();
    let attr = |k: &str| {
        got[0]
            .attributes
            .iter()
            .find(|a| a.key == k)
            .and_then(|a| a.value.clone())
            .and_then(|v| v.value)
    };
    assert!(
        matches!(attr("spira.phase.open"), Some(Value::StringValue(s)) if s == "read"),
        "{:?}",
        attr("spira.phase.open")
    );
    for outer_and_inner in [
        "spira.phase.loop_transitions_at_cut_us",
        "spira.phase.read_at_cut_us",
    ] {
        assert!(
            matches!(attr(outer_and_inner), Some(Value::IntValue(us)) if us > 0),
            "{outer_and_inner}: {:?}",
            attr(outer_and_inner)
        );
    }
    assert!(
        attr("spira.phase.records_page_at_cut_us").is_none(),
        "opened after the cut"
    );
    drop(done);
}

#[test_id(t93m7eh)]
#[test]
fn work_that_outlived_its_deadline_is_reported_with_every_phase_it_finished() {
    let _env = testkit::env_read();
    let store = state_store::phases::Snapshot {
        phases: vec![("run_rows", 40), ("loop_transitions", 5_100_000)],
        ..Default::default()
    };
    let line = super::super::finished_late_line(
        "publish-section",
        std::time::Duration::from_millis(5270),
        &store,
    );
    assert_eq!(line, "spira-lc serve: publish-section finished 5270 ms after receipt, past its deadline: run_rows_us=40 loop_transitions_us=5100000");
}

#[test_id(tp6jy02)]
#[test]
fn a_ledgered_writes_span_says_how_long_the_ledger_lock_and_its_disk_took() {
    let _env = testkit::env_read();
    let sink = Spans::new();
    let r = rig(false, three_seconds());
    let door = Arc::new(super::Door {
        ledger: super::Ledger::keeping(
            std::time::Duration::from_secs(60),
            super::super::record::Record::in_process(Duration::from_secs(60), None),
        ),
        work: Arc::clone(&r.door.work),
        deadlines: three_seconds(),
        task_reads: None,
        host: crate::control::served::process(),
    });
    let argv = ["content", "note", "sp-a", "x", "--writer", "bead.sh"];
    let (code, out) = send_spanned(&door, Some(&sink.sink), &argv, None, Some("req-1"));
    assert_eq!(code, 0, "{out}");
    let spans = sink.received();
    for phase in ["ledger_lock_wait", "ledger_io"] {
        serve_us(&spans[0], &format!("spira.phase.{phase}_us"));
    }
}

#[test_id(tw4hn8c)]
#[test]
fn each_served_call_yields_its_own_time_and_wait_by_verb_and_caller() {
    let _env = testkit::env_read();
    let ten = std::time::Duration::from_secs(10);
    let serve = |argv: &[&str], caller: &str, waited: std::time::Duration| {
        let req = super::Request {
            argv: argv.iter().map(|a| a.to_string()).collect(),
            stdin: None,
            caller: Default::default(),
            task: None,
            request_id: None,
            because: None,
        };
        let now = std::time::Instant::now();
        let accepted = now.checked_sub(waited).unwrap();
        let peer = super::Peer {
            pid: None,
            uid: None,
        };
        let mut called = super::call_request(req, peer, &door_answering(0, None), now, accepted);
        called.caller = caller.to_string();
        super::record_served(None, &called, 0, now, ten);
    };
    serve(
        &["reconcile-content"],
        "source-disk",
        std::time::Duration::ZERO,
    );
    serve(&["work", "sp-abc", "show"], "tw4hn8c", ten);

    let got = crate::slow::take_call_series();
    let value = |name: &str, verb: &str, caller: &str| {
        let labels =
            [("verb", verb), ("caller", caller)].map(|(k, v)| (k.to_string(), v.to_string()));
        let found: Vec<f64> = got
            .iter()
            .filter(|s| s.name == name && s.labels == labels)
            .map(|s| s.value)
            .collect();
        assert_eq!(found.len(), 1, "{name} {verb} {caller}: {got:?}");
        found[0]
    };
    use crate::slow::{CALL_SECONDS, CALL_WAIT_SECONDS};
    assert_eq!(
        value(CALL_SECONDS, "reconcile-content", "source-disk"),
        10.0
    );
    assert!(value(CALL_WAIT_SECONDS, "reconcile-content", "source-disk") < 5.0);
    assert_eq!(value(CALL_SECONDS, "work", "tw4hn8c"), 10.0);
    assert!(value(CALL_WAIT_SECONDS, "work", "tw4hn8c") >= 10.0);
}
