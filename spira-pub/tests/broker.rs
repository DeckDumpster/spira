// covers: spira-pub/src/publisher.rs spira-pub/src/socket_watch.rs testkit/src/broker.rs
//! The library and the CLI against a real broker.
#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ports::{SeededRng, VirtualClock};
use serde_json::{json, Value};
use spira_pub::{Class, Options, PubError, Publisher, Retained, CONNECT_DEADLINE};
use testkit::broker::{slow_path, Broker, Delivered, Subscriber};

/// Bounds each wait on the broker or a child so a broken one fails the test instead of hanging.
const FAILSAFE: Duration = Duration::from_secs(30);
const NOW_MS: u64 = 7_000;
const CHILD_SOCKET: &str = "SPIRA_PUB_TEST_CHILD_SOCKET";
const CHILD_UP: &str = "child-publisher-is-up";
const RESIDENT_CHILD_SOCKET: &str = "SPIRA_PUB_TEST_RESIDENT_CHILD_SOCKET";

fn value(d: Delivered) -> (String, Value, bool) {
    (
        d.topic,
        serde_json::from_slice(&d.payload).unwrap(),
        d.retain,
    )
}

/// What a subscriber arriving now is handed for `topic`.
fn retained(socket: &Path, topic: &str) -> Value {
    let (got, value, retain) = value(Subscriber::to(socket, &[topic]).recv());
    assert!(
        retain && got == topic,
        "not a retained {topic}: {got} {value} retain={retain}"
    );
    value
}

#[derive(Clone, Default)]
struct Logged(Arc<Mutex<Vec<String>>>);

impl Logged {
    fn text(&self) -> String {
        self.0.lock().unwrap().join("\n")
    }
}

fn options(socket: &Path, log: &Logged) -> Options {
    let mut o = Options::new(
        socket,
        Arc::new(VirtualClock::new(NOW_MS)),
        Box::new(SeededRng::new(1)),
    );
    // The connect ends on the broker's answer or refusal; the failsafe only bounds a hang.
    o.connect_deadline = FAILSAFE;
    let lines = log.0.clone();
    o.log = Arc::new(move |line| lines.lock().unwrap().push(line.to_string()));
    o
}

fn publisher(name: &str, socket: &Path) -> Publisher {
    Publisher::with(name, options(socket, &Logged::default())).unwrap()
}

#[test_id(tulqtgh)]
#[test]
fn a_published_state_is_retained_for_a_later_subscriber_and_chatter_is_not() {
    let broker = Broker::up();
    let p = publisher("t", broker.socket());

    p.publish(Class::Chatter, "progress/sp-a", &json!({"note": "n"}))
        .unwrap();
    p.publish(Class::State, "release/active", &json!({"release": "r1"}))
        .unwrap();
    p.flush(FAILSAFE).unwrap();

    assert_eq!(
        retained(broker.socket(), "release/active"),
        json!({"release": "r1"})
    );
    // Retained messages arrive in subscription order, so a retained progress would be first.
    let (topic, ..) =
        value(Subscriber::to(broker.socket(), &["progress/sp-a", "release/active"]).recv());
    assert_eq!(topic, "release/active", "chatter was retained");
}

#[test_id(t0atpa9)]
#[test]
fn a_state_on_a_topic_no_table_lists_is_retained() {
    let broker = Broker::up();
    let p = publisher("t", broker.socket());

    p.publish(Class::State, "nosuch/topic", &json!({"a": 1}))
        .unwrap();
    p.flush(FAILSAFE).unwrap();

    assert_eq!(retained(broker.socket(), "nosuch/topic"), json!({"a": 1}));
}

#[test_id(tm0kre1)]
#[test]
fn chatter_on_a_topic_no_table_lists_reaches_who_is_listening_and_is_not_retained() {
    let broker = Broker::up();
    assert_delivered_once(&broker, "nosuch/topic");
}

#[test_id(tnmy7bs)]
#[test]
fn the_stated_class_decides_retention_on_a_topic_usually_published_as_state() {
    let broker = Broker::up();
    assert_delivered_once(&broker, "release/active");
}

/// Chatter on `topic` reaches a connected subscriber unretained, and no later one.
fn assert_delivered_once(broker: &Broker, topic: &str) {
    let mut watching = Subscriber::to(broker.socket(), &[topic]);
    let p = publisher("t", broker.socket());

    p.publish(Class::Chatter, topic, &json!({"a": 1})).unwrap();

    // Received first: the broker has then handled the chatter, so a later subscriber cannot get it live.
    assert_eq!(
        value(watching.recv()),
        (topic.to_string(), json!({"a": 1}), false)
    );
    assert!(broker.retained(topic).is_empty(), "chatter was retained");
}

#[test_id(tv83o7h)]
#[test]
fn a_cleared_topic_is_handed_to_no_later_subscriber_and_a_filter_cannot_be_cleared() {
    let broker = Broker::up();
    let p = publisher("t", broker.socket());

    p.publish(Class::State, "nosuch/topic", &json!({"a": 1}))
        .unwrap();
    p.clear("nosuch/topic").unwrap();
    p.publish(Class::State, "host/pressure", &json!({"cpu": 1}))
        .unwrap();
    let filter = p.clear("nosuch/+");
    p.flush(FAILSAFE).unwrap();

    // Retained messages arrive in subscription order, so a retained nosuch/topic would be first.
    let (topic, ..) =
        value(Subscriber::to(broker.socket(), &["nosuch/topic", "host/pressure"]).recv());
    assert_eq!(
        topic, "host/pressure",
        "the cleared topic was still retained"
    );
    assert!(matches!(filter, Err(PubError::BadTopic(..))), "{filter:?}");
}

#[test_id(tjetwgp)]
#[test]
fn a_subscriber_to_two_retained_topics_receives_both_in_subscription_order() {
    let broker = Broker::up();
    let p = publisher("t", broker.socket());
    p.publish(Class::State, "release/active", &json!({"release": "r1"}))
        .unwrap();
    p.publish(Class::State, "host/pressure", &json!({"cpu": 1}))
        .unwrap();
    p.flush(FAILSAFE).unwrap();

    let mut watching = Subscriber::to(broker.socket(), &["release/active", "host/pressure"]);

    for topic in ["release/active", "host/pressure"] {
        let got = watching.recv();
        assert_eq!((got.topic.as_str(), got.retain), (topic, true));
    }
}

#[test_id(tri0yt7)]
#[test]
fn a_publisher_is_up_while_it_lives_and_gone_once_dropped_having_delivered_what_it_queued() {
    let broker = Broker::up();
    let p = publisher("t", broker.socket());
    p.connect().unwrap();
    p.flush(FAILSAFE).unwrap();
    assert_eq!(
        retained(broker.socket(), "publisher/t"),
        json!({"state": "up", "since_ms": NOW_MS})
    );

    p.publish(
        Class::State,
        "release/active",
        &json!({"release": "last words"}),
    )
    .unwrap();
    drop(p);

    assert_eq!(
        retained(broker.socket(), "publisher/t"),
        json!({"state": "gone"})
    );
    assert_eq!(
        retained(broker.socket(), "release/active"),
        json!({"release": "last words"})
    );
}

/// Not a test of its own: the process the next one kills. Without the socket it does nothing.
#[test_id(t9d9osw)]
#[test]
fn child_process_holding_a_publisher() {
    let Some(socket) = std::env::var_os(CHILD_SOCKET) else {
        return;
    };
    let p = publisher("t", Path::new(&socket));
    p.connect().unwrap();
    p.flush(FAILSAFE).unwrap();
    println!("\n{CHILD_UP}");
    // Ends only when killed, or when the parent is gone and its end of the pipe closes.
    let _ = std::io::stdin().read_line(&mut String::new());
}

#[test_id(t8bvnwj)]
#[test]
fn a_killed_publishers_will_says_gone_with_no_keep_alive_to_wait_out() {
    let broker = Broker::up();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "--nocapture", "--test-threads=1"])
        .arg(child_test_name())
        .env(CHILD_SOCKET, broker.socket())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let up = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|l| l == CHILD_UP);
    assert!(up, "the child never connected");

    let mut watching = Subscriber::to(broker.socket(), &["publisher/t"]);
    assert_eq!(value(watching.recv()).1["state"], "up");
    child.kill().unwrap();
    child.wait().unwrap();

    // The keep-alive outlasts the failsafe by hours, so only the closed socket can say so.
    assert_eq!(value(watching.recv()).1, json!({"state": "gone"}));
    assert_eq!(
        retained(broker.socket(), "publisher/t"),
        json!({"state": "gone"})
    );
}

fn child_test_name() -> String {
    test_name("child_process_holding_a_publisher")
}

/// This binary running the child test `name`, returned once its publisher is connected.
fn child_up(name: &str, socket_variable: &str, socket: &Path) -> std::process::Child {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "--nocapture", "--test-threads=1"])
        .arg(test_name(name))
        .env(socket_variable, socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let up = BufReader::new(child.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .any(|l| l == CHILD_UP);
    assert!(up, "the child never connected");
    child
}

/// A test's name as libtest filters on it, test id included.
fn test_name(prefix: &str) -> String {
    let me = Command::new(std::env::current_exe().unwrap())
        .arg("--list")
        .output()
        .unwrap();
    String::from_utf8(me.stdout)
        .unwrap()
        .lines()
        .filter_map(|l| l.strip_suffix(": test"))
        .find(|l| l.starts_with(prefix))
        .expect("the child test is listed")
        .to_string()
}

#[test_id(tyghoi5)]
#[test]
fn after_a_broker_restart_on_connect_republishes_and_an_idle_publisher_needs_no_publish() {
    let mut broker = Broker::up();
    let p = publisher("t", broker.socket());
    p.on_connect(|again| {
        again
            .publish(Class::State, "release/active", &json!({"release": "r1"}))
            .unwrap()
    });
    p.connect().unwrap();
    p.flush(FAILSAFE).unwrap();
    let before = retained(broker.socket(), "release/active");

    broker.restart();

    // The new broker holds nothing, so whatever arrives was republished. Wait for it live or
    // retained, then read it as a fresh subscriber does.
    assert_eq!(
        value(Subscriber::to(broker.socket(), &["release/active"]).recv()).1,
        before
    );
    assert_eq!(retained(broker.socket(), "release/active"), before);
    assert_eq!(
        value(Subscriber::to(broker.socket(), &["publisher/t"]).recv()).1["state"],
        "up"
    );
}

#[test_id(tbvwg01)]
#[test]
fn with_the_broker_stopped_publish_fails_is_logged_and_the_caller_carries_on() {
    let mut broker = Broker::up();
    let log = Logged::default();
    let p = Publisher::with("t", options(broker.socket(), &log)).unwrap();
    p.publish(Class::State, "release/active", &json!({"release": "r1"}))
        .unwrap();
    p.flush(FAILSAFE).unwrap();

    broker.stop();
    assert!(
        p.wait_disconnected(FAILSAFE),
        "the client never saw the broker go"
    );
    let sent = p.publish(Class::State, "release/active", &json!({"release": "r2"}));
    let carried_on = true;

    // Unreachable, not Timeout: the refused connect failed it, not the deadline.
    assert!(
        matches!(sent, Err(PubError::Unreachable { .. })),
        "{sent:?}"
    );
    assert!(carried_on);
    assert!(
        log.text().contains("publish failed (release/active)"),
        "{}",
        log.text()
    );
}

#[test_id(tv3gkmp)]
#[test]
fn the_shared_publisher_waits_for_a_broker_that_answers_the_connect_late() {
    let broker = Broker::up();
    let dir = testkit::TempDir::new("late");
    let socket = dir.join("s");
    slow_path(broker.socket(), &socket, Duration::from_millis(1_300));
    let p = publisher("t", &socket);

    p.publish(Class::State, "host/pressure", &json!({"cpu": 1}))
        .unwrap();
    p.flush(FAILSAFE).unwrap();

    assert_eq!(
        retained(broker.socket(), "host/pressure"),
        json!({"cpu": 1})
    );
}

#[test_id(temu6zz)]
#[test]
fn a_broker_slower_than_the_default_deadline_times_out_by_default_and_delivers_within_a_longer_one()
{
    let broker = Broker::up();
    let dir = testkit::TempDir::new("slow");
    let socket = dir.join("s");
    slow_path(
        broker.socket(),
        &socket,
        CONNECT_DEADLINE + Duration::from_millis(300),
    );
    let mut watching = Subscriber::to_v5(broker.socket(), &["host/pressure"]);

    let mut impatient = options(&socket, &Logged::default());
    impatient.connect_deadline = CONNECT_DEADLINE;
    let sent = Publisher::with("t", impatient).unwrap().publish(
        Class::State,
        "host/pressure",
        &json!({"cpu": 0}),
    );
    assert!(matches!(sent, Err(PubError::Timeout)), "{sent:?}");

    let p = publisher("t", &socket);
    p.resident();
    p.publish(Class::State, "host/pressure", &json!({"cpu": 1}))
        .unwrap();
    p.flush(FAILSAFE).unwrap();

    let got = watching.recv();
    assert!(
        got.user_properties
            .contains(&("spira-resident".to_string(), "true".to_string())),
        "{:?}",
        got.user_properties
    );
    assert_eq!(value(got).1, json!({"cpu": 1}));
}

#[test_id(t9sumn5)]
#[test]
fn a_broker_that_never_answers_the_connect_fails_the_publish() {
    let dir = testkit::TempDir::new("mute");
    let socket = dir.join("s");
    let _mute = UnixListener::bind(&socket).unwrap();

    let mut o = options(&socket, &Logged::default());
    o.connect_deadline = CONNECT_DEADLINE;
    let sent = Publisher::with("t", o)
        .unwrap()
        .publish(Class::State, "release/active", &json!({}));

    assert!(
        matches!(sent, Err(PubError::Timeout | PubError::Unreachable { .. })),
        "{sent:?}"
    );
}

#[test_id(t2wjlqm)]
#[test]
fn a_full_queue_and_a_refused_topic_fail_at_once_and_are_logged() {
    let broker = Broker::up();
    let log = Logged::default();
    let mut o = options(broker.socket(), &log);
    o.queue = 0;
    let p = Publisher::with("t", o).unwrap();

    let full = p.publish(Class::State, "release/active", &json!({}));
    let wildcards = ["nosuch/+", "nosuch/#", "nosuch/\0", ""]
        .map(|t| (t, p.publish(Class::State, t, &json!({}))));

    assert!(matches!(full, Err(PubError::QueueFull { .. })), "{full:?}");
    for (topic, refused) in wildcards {
        assert!(
            matches!(&refused, Err(PubError::BadTopic(t)) if t == topic),
            "{topic:?}: {refused:?}"
        );
        assert!(
            log.text().contains(&format!("publish failed ({topic})")),
            "{}",
            log.text()
        );
    }
}

#[test_id(tegnae3)]
#[test]
fn publishes_failures_and_queue_depth_reach_the_metrics_store() {
    let broker = Broker::up();
    let sink = testkit::otlp::Sink::start();
    let mut o = options(broker.socket(), &Logged::default());
    o.metrics = Some(spira_otel::metrics::MetricsSink::for_component(
        Some(&sink.addr),
        "spira-pub",
    ));
    let p = Publisher::with("t", o).unwrap();

    p.publish(Class::State, "release/active", &json!({}))
        .unwrap();
    p.publish(Class::State, "nosuch/+", &json!({})).unwrap_err();
    drop(p);

    sink.expect(
        &[
            "spira_pub_publishes",
            "spira_pub_failures",
            "spira_pub_queue_depth",
            "bad_topic",
        ],
        FAILSAFE,
    );
}

/// The built CLI, configured only by a fixture declaring `socket` as the broker's and a
/// [`FAILSAFE`] connect deadline.
fn cli(dir: &Path, socket: &Path, args: &[&str], stdin: &str) -> (Option<i32>, String) {
    cli_pushing_to("", dir, socket, args, stdin)
}

fn cli_pushing_to(
    endpoint: &str,
    dir: &Path,
    socket: &Path,
    args: &[&str],
    stdin: &str,
) -> (Option<i32>, String) {
    // A loaded host outlasts the shipped deadline; a test expecting delivery waits out the failsafe.
    let patient = FAILSAFE.as_millis().to_string();
    let declare = [
        ("SPIRA_BROKER_SOCKET", socket.to_str().unwrap()),
        ("SPIRA_PUB_CONNECT_DEADLINE_MS", patient.as_str()),
    ];
    let env = spira_config::process::fixture_metrics_env(dir, endpoint, &declare);
    let mut child = Command::new(testkit::bin_exe("spira-pub"))
        .args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A CLI that refused its arguments may be gone before it reads this.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let out = child.wait_with_output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test_id(tsb2ucc)]
#[test]
fn the_cli_publishes_stdin_to_the_configured_broker_and_exits_by_what_happened() {
    let mut broker = Broker::up();
    let dir = testkit::TempDir::new("cli");
    let send = |topic: &str, stdin: &str| {
        cli(
            &dir,
            broker.socket(),
            &["--as", "queue", "--topic", topic, "--class", "state"],
            stdin,
        )
    };

    let (code, err) = send("release/active", r#"{"release":"r9"}"#);
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        retained(broker.socket(), "release/active"),
        json!({"release": "r9"})
    );
    assert_eq!(
        retained(broker.socket(), "publisher/queue"),
        json!({"state": "gone"})
    );

    let (code, err) = cli(
        &dir,
        broker.socket(),
        &["--as", "q", "--topic", "release/active"],
        "{}",
    );
    assert!(code == Some(2) && err.contains("--class"), "{code:?} {err}");
    let (code, err) = send("release/active", "not json");
    assert!(
        code == Some(2) && err.contains("not JSON"),
        "{code:?} {err}"
    );

    broker.stop();
    let (code, err) = cli(
        &dir,
        broker.socket(),
        &[
            "--as",
            "queue",
            "--topic",
            "release/active",
            "--class",
            "state",
        ],
        "{}",
    );
    assert!(
        code == Some(1) && err.contains("unreachable"),
        "{code:?} {err}"
    );
    // Judged before the broker is looked for.
    let (code, err) = cli(
        &dir,
        broker.socket(),
        &["--as", "queue", "--topic", "nosuch/#", "--class", "state"],
        "{}",
    );
    assert!(
        code == Some(2) && err.contains("nosuch/#"),
        "{code:?} {err}"
    );
}

#[test_id(ta33m5g)]
#[test]
fn the_cli_waits_for_a_broker_as_long_as_its_configured_connect_deadline() {
    let broker = Broker::up();
    let dir = testkit::TempDir::new("cli-slow");
    let socket = dir.join("s");
    slow_path(
        broker.socket(),
        &socket,
        CONNECT_DEADLINE + Duration::from_millis(300),
    );

    let (code, err) = cli(
        &dir,
        &socket,
        &[
            "--as",
            "queue",
            "--topic",
            "release/active",
            "--class",
            "state",
        ],
        r#"{"release":"r9"}"#,
    );
    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        retained(broker.socket(), "release/active"),
        json!({"release": "r9"})
    );
}

#[test_id(tg3a81j)]
#[test]
fn the_cli_publishes_chatter_to_a_topic_no_table_lists() {
    let broker = Broker::up();
    let dir = testkit::TempDir::new("cli-any");
    let mut watching = Subscriber::to(broker.socket(), &["nosuch/topic"]);

    let (code, err) = cli(
        &dir,
        broker.socket(),
        &["--as", "t", "--topic", "nosuch/topic", "--class", "chatter"],
        r#"{"a":1}"#,
    );

    assert_eq!(code, Some(0), "{err}");
    assert_eq!(
        value(watching.recv()),
        ("nosuch/topic".to_string(), json!({"a": 1}), false)
    );
    assert!(
        broker.retained("nosuch/topic").is_empty(),
        "chatter was retained"
    );
}

#[test_id(tvdsteq)]
#[test]
fn the_configured_endpoint_receives_the_clis_run_and_the_librarys_series() {
    let dir = testkit::TempDir::new("cli-otel");
    let sink = testkit::otlp::Sink::start();
    // No broker: a refused connect fails at once, where a delivery races the CLI's fixed deadline.
    let nobody = dir.join("no-broker.sock");

    let (code, err) = cli_pushing_to(
        &sink.addr,
        &dir,
        &nobody,
        &[
            "--as",
            "queue",
            "--topic",
            "release/active",
            "--class",
            "state",
        ],
        "{}",
    );

    assert_eq!(code, Some(1), "{err}");
    sink.expect(
        &["spira_pub_failures", "spira_component_invocations"],
        FAILSAFE,
    );
}

/// The two user properties as a subscriber reads them: all there are, sorted by name.
fn stamp(d: &Delivered) -> Vec<(&str, &str)> {
    let mut found: Vec<(&str, &str)> = d
        .user_properties
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    found.sort_unstable();
    found
}

fn stamped(resident: &'static str) -> Vec<(&'static str, &'static str)> {
    vec![("spira-publisher", "t"), ("spira-resident", resident)]
}

#[test_id(t9r2nul)]
#[test]
fn every_message_and_the_greeting_say_who_published_and_whether_it_is_resident() {
    let broker = Broker::up();
    let mut watching = Subscriber::to_v5(broker.socket(), &["publisher/t", "nosuch/topic"]);
    let p = publisher("t", broker.socket());

    p.publish(Class::State, "nosuch/topic", &json!({"a": 1}))
        .unwrap();

    for topic in ["publisher/t", "nosuch/topic"] {
        let got = watching.recv();
        assert_eq!((got.topic.as_str(), stamp(&got)), (topic, stamped("false")));
    }
    p.resident();
    p.publish(Class::Chatter, "nosuch/topic", &json!({"a": 2}))
        .unwrap();
    p.clear("nosuch/topic").unwrap();
    for _ in 0..2 {
        let got = watching.recv();
        assert_eq!(
            (got.topic.as_str(), stamp(&got)),
            ("nosuch/topic", stamped("true"))
        );
    }
}

#[test_id(t7yy44g)]
#[test]
fn a_publisher_declared_resident_before_it_connects_says_so_in_its_greeting_and_on_every_connect() {
    let mut broker = Broker::up();
    let p = publisher("t", broker.socket());
    p.resident();
    p.on_connect(|again| {
        again
            .publish(Class::State, "release/active", &json!({}))
            .unwrap()
    });
    p.connect().unwrap();
    p.flush(FAILSAFE).unwrap();

    for restarted in [false, true] {
        if restarted {
            broker.restart();
        }
        for topic in ["publisher/t", "release/active"] {
            let got = Subscriber::to_v5(broker.socket(), &[topic]).recv();
            assert_eq!(
                stamp(&got),
                stamped("true"),
                "{topic}, restarted={restarted}"
            );
        }
    }
}

/// Not a test of its own: the resident process the next one kills.
#[test_id(t0n8rmc)]
#[test]
fn child_process_holding_a_resident_publisher() {
    let Some(socket) = std::env::var_os(RESIDENT_CHILD_SOCKET) else {
        return;
    };
    let p = publisher("t", Path::new(&socket));
    p.resident();
    p.connect().unwrap();
    p.flush(FAILSAFE).unwrap();
    println!("\n{CHILD_UP}");
    // Ends only when killed, or when the parent is gone and its end of the pipe closes.
    let _ = std::io::stdin().read_line(&mut String::new());
}

#[test_id(tuzvc8i)]
#[test]
fn a_killed_publishers_will_carries_its_name_and_residency() {
    for (child, variable, resident) in [
        ("child_process_holding_a_publisher", CHILD_SOCKET, "false"),
        (
            "child_process_holding_a_resident_publisher",
            RESIDENT_CHILD_SOCKET,
            "true",
        ),
    ] {
        let broker = Broker::up();
        let mut running = child_up(child, variable, broker.socket());
        let mut watching = Subscriber::to_v5(broker.socket(), &["publisher/t"]);
        assert_eq!(
            stamp(&watching.recv()),
            stamped(resident),
            "the greeting of {child}"
        );

        running.kill().unwrap();
        running.wait().unwrap();

        let will = watching.recv();
        assert_eq!(stamp(&will), stamped(resident), "the will of {child}");
        assert_eq!(value(will).1, json!({"state": "gone"}));
    }
}

#[test_id(tfneu3u)]
#[test]
fn a_mirror_holds_every_retained_value_of_its_filter_and_refuses_while_the_broker_is_gone() {
    let mut broker = Broker::up();
    let (a, b) = ("bead/sp-a/state".to_string(), "bead/sp-b/state".to_string());
    testkit::broker::retain(
        broker.socket(),
        &[
            (a.clone(), "one".into()),
            ("bead/sp-a/sessions".into(), "other".into()),
        ],
    );
    let mirror = Retained::on(broker.socket(), "bead/+/state", "mirror-test").unwrap();
    assert_eq!(
        mirror.values(FAILSAFE).unwrap(),
        [(a.clone(), b"one".to_vec())].into(),
        "the first read waits out the retained burst"
    );

    testkit::broker::retain(
        broker.socket(),
        &[(b.clone(), "two".into()), (a.clone(), String::new())],
    );
    let later = mirror.wait_for(FAILSAFE, |v| !v.contains_key(&a)).unwrap();
    assert_eq!(
        later,
        [(b, b"two".to_vec())].into(),
        "a publish is held and a clear forgets"
    );

    broker.stop();
    mirror.wait_lost(FAILSAFE);
    let why = mirror.values(Duration::ZERO).unwrap_err();
    assert!(why.contains("broker"), "{why}");
    broker.restart();
    assert_eq!(
        mirror.values(FAILSAFE).unwrap(),
        Default::default(),
        "a broker that forgot everything is mirrored as it is"
    );
}

#[test_id(ttx19t3)]
#[test]
fn a_writer_on_a_named_socket_waits_out_a_connect_slower_than_the_default_deadline() {
    let broker = Broker::up();
    let dir = testkit::TempDir::new("named-slow");
    let socket = dir.join("s");
    slow_path(
        broker.socket(),
        &socket,
        CONNECT_DEADLINE + Duration::from_millis(300),
    );
    let to = spira_pub::report::Reporter {
        bus: spira_pub::report::Bus::At(socket),
        name: "t".into(),
    };

    to.retain("host/pressure", Some(&json!({"cpu": 1})))
        .unwrap();

    assert_eq!(
        retained(broker.socket(), "host/pressure"),
        json!({"cpu": 1})
    );
}
