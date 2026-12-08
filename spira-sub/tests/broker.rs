// covers: spira-sub/src/run.rs spira-sub/src/client.rs spira-sub/src/main.rs
//! The built `spira-sub` against a real broker: `run`, the commands and `follow`.
#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use ports::{SeededRng, VirtualClock};
use serde_json::{json, Value};
use spira_pub::{Options, Publisher};
use spira_sub::client::Receiving;
use spira_sub::protocol::{Delivery, Reply, Request};
use testkit::broker::{Broker, Process, Subscriber};
use testkit::{ChildGuard, TempDir};

/// Bounds each wait on the broker or a child so a broken one fails the test instead of hanging.
const FAILSAFE: Duration = Duration::from_secs(30);

/// The environment of the built binary: a fixture config naming `broker` and a control
/// directory of this test's own.
struct World {
    dir: TempDir,
    env: Vec<(&'static str, String)>,
}

impl World {
    fn new(broker: &Path) -> World {
        World::pushing_to("", broker)
    }

    /// A `run` that tells a going at once, so no other test waits out a grace.
    fn pushing_to(metrics: &str, broker: &Path) -> World {
        World::configured(metrics, broker, "0")
    }

    fn configured(metrics: &str, broker: &Path, gone_grace_secs: &str) -> World {
        let dir = TempDir::new("sub");
        let control = dir.join("c").display().to_string();
        let (state, projects) = (
            dir.join("run").display().to_string(),
            dir.join("projects").display().to_string(),
        );
        let declare = [
            ("SPIRA_BROKER_SOCKET", broker.to_str().unwrap()),
            ("SPIRA_SUB_CONTROL_DIR", control.as_str()),
            ("SPIRA_RUN", state.as_str()),
            ("SPIRA_TOKEN_PROJECTS", projects.as_str()),
            ("SPIRA_SUB_GONE_GRACE_SECS", gone_grace_secs),
        ];
        let mut env = spira_config::process::fixture_metrics_env(&dir, metrics, &declare);
        env.push(("SPIRA_LC_BIN", stand_in_store(&dir)));
        World { dir, env }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(testkit::bin_exe("spira-sub"));
        command
            .args(args)
            .env_clear()
            .envs(self.env.clone())
            .stdin(Stdio::null());
        command
    }

    fn call(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = self.command(args).output().unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).trim().to_string();
        (out.status.code(), text(&out.stdout), text(&out.stderr))
    }

    /// A command that must succeed with the broker's confirmation; its stdout.
    fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.call(args);
        assert!(
            code == Some(0) && err.is_empty(),
            "{args:?}: {code:?} {out} {err}"
        );
        out
    }

    fn set_file(&self) -> PathBuf {
        self.dir.join("c/concierge.subs")
    }

    /// `run`, returned once `subscriber/concierge` reads up.
    fn run(&self, broker: &Path) -> ChildGuard {
        self.spawn_run(broker, &mut self.command(&["run", "--as", "concierge"]))
    }

    /// [`run`](World::run), with what it logs.
    fn run_noted(&self, broker: &Path) -> (ChildGuard, Receiver<String>) {
        let mut command = self.command(&["run", "--as", "concierge"]);
        command.stderr(Stdio::piped());
        let mut run = self.spawn_run(broker, &mut command);
        let logged = pipe(run.pipes().1.unwrap());
        (run, logged)
    }

    fn spawn_run(&self, broker: &Path, command: &mut Command) -> ChildGuard {
        self.until_unlocked();
        let mut watching = Subscriber::to(broker, &["subscriber/concierge"]);
        let run = ChildGuard::spawn(command);
        until(&mut watching, "up");
        run
    }

    /// Until no earlier `run` holds the instance lock: a reaped leader and its `gone` do not
    /// mean every process sharing the lock's open file has exited.
    fn until_unlocked(&self) {
        let Ok(file) = std::fs::File::open(self.dir.join("c/concierge.lock")) else {
            return;
        };
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            // SAFETY: flock on an fd this thread owns; closing it releases the lock.
            let rc = unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&file), libc::LOCK_EX) };
            // Released before the caller hears, or the `run` it starts next finds it held.
            drop(file);
            tx.send(rc).ok();
        });
        assert_eq!(
            rx.recv_timeout(FAILSAFE),
            Ok(0),
            "an earlier run still holds the lock"
        );
    }

    fn receive(&self) -> Receiving {
        spira_sub::client::receive(&spira_sub::run::socket_path(
            &self.dir.join("c"),
            "concierge",
        ))
        .unwrap()
    }

    /// Two `--once` subscriptions, each with the value that fires it.
    fn add_two_once_to_spend(&self, broker: &Path) {
        self.ok(&["add", "release/active", "--once"]);
        self.ok(&["add", "bead/sp-a/state", "--once"]);
        let p = publisher("t", broker);
        publish(&p, "release/active", json!({"release": "r1"}));
        publish(&p, "bead/sp-a/state", json!({"state": "LANDED"}));
    }

    /// Both of [`add_two_once_to_spend`](World::add_two_once_to_spend) are still held.
    fn both_are_undelivered(&self) {
        let screen = self.ok(&["list"]);
        assert!(
            screen
                .replace("\n    ", "")
                .lines()
                .next()
                .unwrap()
                .ends_with("undelivered 2"),
            "{screen}"
        );
        assert_eq!(
            screen
                .replace("\n    ", "")
                .matches(", 1 undelivered")
                .count(),
            2,
            "{screen}"
        );
        let saved = std::fs::read_to_string(self.set_file()).unwrap();
        assert!(
            saved.contains("release/active") && saved.contains("bead/sp-a/state"),
            "{saved}"
        );
    }

    /// `follow`, returned once it says it is attached.
    fn follow(&self) -> Follow {
        let follow = self.start_follow(&["follow"]);
        follow.noted("following");
        follow
    }

    fn start_follow(&self, args: &[&str]) -> Follow {
        let mut command = self.command(args);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = ChildGuard::spawn(&mut command);
        let (stdout, stderr) = child.pipes();
        let (lines, notes) = (pipe(stdout.unwrap()), pipe(stderr.unwrap()));
        Follow {
            _child: child,
            lines,
            notes,
        }
    }
}

/// The record the stand-in answers `topics` with: these families and their residents.
fn record(dir: &Path, families: &[(&str, &str)]) {
    let rows: Vec<Value> = families.iter().map(|(family, resident)| json!({"family": family, "resident": resident.split_whitespace().collect::<Vec<_>>()})).collect();
    std::fs::write(
        dir.join("record"),
        format!("{}\n", json!({"topics": rows, "next": null})),
    )
    .unwrap();
}

/// A `spira-lc` whose `topics` answers the record in `dir`.
fn stand_in_store(dir: &Path) -> String {
    record(
        dir,
        &[
            ("bead/+/state", "lc-serve"),
            ("gate/r/+", ""),
            ("progress/+", ""),
            ("release/active", ""),
            ("round/r/+", ""),
        ],
    );
    let bin = dir.join("spira-lc");
    testkit::write_exe(
        &bin,
        &format!(
            "#!/bin/sh\nread -r answer < '{}'\nprintf '%s\\n' \"$answer\"\n",
            dir.join("record").display()
        ),
    );
    bin.display().to_string()
}

fn pipe(from: impl std::io::Read + Send + 'static) -> Receiver<String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        BufReader::new(from)
            .lines()
            .map_while(Result::ok)
            .try_for_each(|l| tx.send(l).ok())
    });
    rx
}

struct Follow {
    _child: ChildGuard,
    lines: Receiver<String>,
    notes: Receiver<String>,
}

impl Follow {
    fn next(&self) -> String {
        self.lines
            .recv_timeout(FAILSAFE)
            .expect("no delivery line arrived")
    }

    fn noted(&self, what: &str) {
        loop {
            let note = self
                .notes
                .recv_timeout(FAILSAFE)
                .unwrap_or_else(|e| panic!("follow never said {what:?}: {e}"));
            if note.contains(what) {
                return;
            }
        }
    }
}

/// The next delivery, waited for no longer than [`FAILSAFE`].
fn next_of(mut receiving: Receiving) -> (Receiving, Option<Delivery>) {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let next = receiving.next();
        let _ = tx.send((receiving, next));
    });
    rx.recv_timeout(FAILSAFE)
        .expect("no delivery arrived, and the stream stayed open")
}

/// The next delivery, which must be `text`, acked.
fn acked(receiving: Receiving, text: &str) -> Receiving {
    let (mut receiving, delivery) = next_of(receiving);
    let delivery = delivery.expect("the stream ended");
    assert_eq!(delivery.text, text);
    receiving.ack(delivery.seq).unwrap();
    receiving
}

/// The next two deliveries, in the order of their subscriptions.
fn both(mut receiving: Receiving) -> (Receiving, Vec<Delivery>) {
    let mut got = Vec::new();
    for _ in 0..2 {
        let (back, next) = next_of(receiving);
        receiving = back;
        got.push(next.expect("the stream ended"));
    }
    got.sort_by(|a, b| a.subs.cmp(&b.subs));
    let said: Vec<(&[String], &str)> = got.iter().map(|d| (&d.subs[..], d.text.as_str())).collect();
    let (once, at) = (["s1".to_string()], ["s2".to_string()]);
    assert_eq!(
        said,
        [
            (&once[..], "[sub:s1] release/active release=r1"),
            (&at[..], "[sub:s2] bead/sp-a/state state=LANDED")
        ]
    );
    (receiving, got)
}

/// Reads `watching` until `subscriber/concierge` says `state`.
fn until(watching: &mut Subscriber, state: &str) {
    while !serde_json::from_slice::<Value>(&watching.recv().payload)
        .is_ok_and(|v| v["state"] == state)
    {}
}

fn publisher(name: &str, socket: &Path) -> Publisher {
    let options = Options::new(
        socket,
        Arc::new(VirtualClock::new(7_000)),
        Box::new(SeededRng::new(1)),
    );
    Publisher::with(name, options).unwrap()
}

/// Connects `p`, retrying past [`spira_pub::CONNECT_DEADLINE`]: a loaded host can take longer
/// than that to reach a broker, and a test of what arrives must not turn on how fast.
fn up(p: &Publisher) {
    let attempts = FAILSAFE.as_millis() / spira_pub::CONNECT_DEADLINE.as_millis();
    let failed = (0..attempts).map_while(|_| p.connect().err()).last();
    assert!(
        p.connect().is_ok(),
        "the broker never took a connection in {attempts} attempts: {failed:?}"
    );
}

fn publish(p: &Publisher, topic: &str, value: Value) {
    up(p);
    p.publish(spira_pub::Class::State, topic, &value).unwrap();
    p.flush(FAILSAFE).unwrap();
}

/// The shipped broker config, also logging each client's connect to `log`.
fn logging_broker(dir: &Path) -> (Process, PathBuf, PathBuf) {
    let (socket, log, conf) = (dir.join("s"), dir.join("log"), dir.join("mosquitto.conf"));
    let shipped = include_str!("../../systemd/mosquitto.conf");
    for slot in [
        "connection_messages false",
        "log_dest stderr",
        "@SPIRA_BROKER_SOCKET@",
    ] {
        assert!(
            shipped.contains(slot),
            "the shipped config no longer says {slot}"
        );
    }
    let text = shipped
        .replace("@SPIRA_BROKER_SOCKET@", socket.to_str().unwrap())
        .replace(
            "connection_messages false",
            "connection_messages true\nlog_type notice\nlog_type information",
        )
        .replace(
            "log_dest stderr",
            &format!("log_dest file {}", log.display()),
        );
    std::fs::write(&conf, text).unwrap();
    (Process::start(dir, &conf), socket, log)
}

#[test_id(ti5vlho)]
#[test]
fn add_and_drop_change_what_arrives_over_one_connection_that_never_reconnects() {
    let dir = TempDir::new("mq-log");
    let (broker, socket, log) = logging_broker(&dir);
    let world = World::new(&socket);
    let run = world.run(&socket);
    let follow = world.follow();
    let bridge = publisher("t", &socket);

    assert_eq!(world.ok(&["add", "release/active"]), "s1");
    assert_eq!(
        world.ok(&["add", "bead/+/state", "--note", "landed?"]),
        "s2"
    );
    publish(&bridge, "bead/sp-a/state", json!({"state": "LANDED"}));
    assert_eq!(
        follow.next(),
        "[sub:s2] bead/sp-a/state state=LANDED — landed?"
    );

    world.ok(&["drop", "s2"]);
    publish(&bridge, "bead/sp-a/state", json!({"state": "DONE"}));
    // The marker follows the dropped topic from one publisher, so anything for s2 would be first.
    publish(&bridge, "release/active", json!({"release": "r1"}));
    assert_eq!(follow.next(), "[sub:s1] release/active release=r1");

    let screen = world.ok(&["list"]);
    assert!(
        screen.contains("s1 release/active") && !screen.contains("s2 "),
        "{screen}"
    );

    drop(run);
    drop(bridge);
    broker.stop_clean();
    let logged = std::fs::read_to_string(&log).unwrap();
    let connects: Vec<&str> = logged
        .lines()
        .filter(|l| l.contains("New client connected") && l.contains("spira-sub"))
        .collect();
    assert!(
        connects.len() == 1 && connects[0].contains(" as spira-sub-concierge "),
        "{logged}"
    );
}

#[test_id(tj49f9m)]
#[test]
fn a_subscription_made_after_a_state_publish_is_handed_the_retained_value_at_once() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let receiving = world.receive();
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );

    world.ok(&["add", "release/active", "--once", "--note", "activated?"]);

    let _receiving = acked(receiving, "[sub:s1] release/active release=r1 — activated?");
    world.until_spent("release/active");
    assert!(
        world.ok(&["list"]).contains("no subscriptions"),
        "--once is spent"
    );
}

#[test_id(t0fjsoq)]
#[test]
fn a_malformed_filter_and_an_unknown_id_are_refused_with_exit_2() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (code, _, err) = world.call(&["add", "bead/#/state"]);
    assert!(
        code == Some(2) && err.contains("bead/#/state"),
        "{code:?} {err}"
    );
    let (code, _, err) = world.call(&["list"]);
    assert!(
        code == Some(1) && err.contains("spira-sub run"),
        "{code:?} {err}"
    );
    let _run = world.run(broker.socket());
    let (code, _, err) = world.call(&["drop", "s9"]);
    assert!(code == Some(2) && err.contains("s9"), "{code:?} {err}");
}

#[test_id(tqj1h9h)]
#[test]
fn a_filter_no_published_topic_matches_is_subscribed_with_a_warning() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let follow = world.follow();

    let (code, out, err) = world.call(&["add", "nosuch/#"]);

    assert_eq!((code, out.as_str()), (Some(0), "s1"), "{err}");
    assert_eq!(
        err,
        r#"spira-sub: filter "nosuch/#" matches no topic ever published; subscribed anyway"#
    );
    publish(
        &publisher("t", broker.socket()),
        "nosuch/thing",
        json!({"n": 1}),
    );
    assert_eq!(follow.next(), "[sub:s1] nosuch/thing n=1");
}

#[test_id(tmkr6bi)]
#[test]
fn the_publishers_class_decides_whether_an_equal_value_is_printed_again() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let follow = world.follow();
    let (code, _, err) = world.call(&["add", "unlisted/+"]);
    assert_eq!(code, Some(0), "{err}");
    let p = publisher("t", broker.socket());

    for (topic, class) in [
        ("unlisted/state", spira_pub::Class::State),
        ("unlisted/chatter", spira_pub::Class::Chatter),
    ] {
        for _ in 0..2 {
            p.publish(class, topic, &json!({"n": 1})).unwrap();
            p.flush(FAILSAFE).unwrap();
        }
    }
    publish(&p, "unlisted/end", json!({"n": 2}));

    let seen: Vec<String> = std::iter::repeat_with(|| follow.next())
        .take_while(|l| !l.contains("unlisted/end"))
        .collect();
    assert_eq!(
        seen,
        [
            "[sub:s1] unlisted/state n=1",
            "[sub:s1] unlisted/chatter n=1",
            "[sub:s1] unlisted/chatter n=1"
        ]
    );
}

#[test_id(tezmsxw)]
#[test]
fn a_killed_client_reads_gone_and_a_restarted_one_resubscribes_from_its_set_file() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    world.ok(&["add", "release/active", "--note", "kept"]);
    let mut watching = Subscriber::to(broker.socket(), &["subscriber/concierge"]);

    // Keep-alive is 0, so only the closed socket can tell the broker.
    drop(run);
    until(&mut watching, "gone");
    let saved = std::fs::read_to_string(world.set_file()).unwrap();
    assert!(saved.contains("release/active"), "{saved}");

    let _again = world.run(broker.socket());
    let follow = world.follow();
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r2"}),
    );

    assert_eq!(follow.next(), "[sub:s1] release/active release=r2 — kept");
    assert!(
        !std::fs::read_to_string(world.set_file())
            .unwrap()
            .contains("r2"),
        "the set file holds no message"
    );
}

#[test_id(t4yf7hu)]
#[test]
fn a_reattached_reader_and_a_restarted_run_deliver_nothing_already_delivered() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let run = world.run(broker.socket());
    let first = world.receive_for("sess-a");
    world.ok(&["add", "release/active"]);
    world.ok(&["add", "gate/#"]);
    let p = publisher("t", broker.socket());
    publish(&p, "release/active", json!({"release": "r1"}));
    let first = acked(first, "[sub:s1] release/active release=r1");
    world.until_set("release/active", "given", |set| {
        set.contains("\"release/active\":")
    });
    drop(first);

    let again = world.receive_for("sess-a");
    publish(&p, "gate/r/sp-a", json!({"rc": 0}));
    let again = acked(again, "[sub:s2] gate/r/sp-a rc=0");
    world.until_set("gate/r/sp-a", "given", |set| {
        set.contains("\"gate/r/sp-a\":")
    });

    stop_run(broker.socket(), run);
    drop(again);
    let _restarted = world.run(broker.socket());
    let restarted = world.receive_for("sess-a");
    // Acknowledged after the restart's own subscribes, so r1 has reached `run` by now.
    world.ok(&["add", "round/#"]);
    publish(&p, "gate/r/sp-b", json!({"rc": 0}));
    acked(restarted, "[sub:s2] gate/r/sp-b rc=0");
}

#[test_id(tk9jlyz)]
#[test]
fn one_follow_carries_on_across_a_restarted_run() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    let follow = world.follow();
    world.ok(&["add", "gate/#"]);
    let p = publisher("t", broker.socket());
    publish(&p, "gate/r/sp-a", json!({"rc": 0}));
    assert_eq!(follow.next(), "[sub:s1] gate/r/sp-a rc=0");

    drop(run);
    follow.noted("went away");
    let _restarted = world.run(broker.socket());
    follow.noted("following");
    publish(&p, "gate/r/sp-b", json!({"rc": 1}));

    // Nothing marked sp-a as seen, so the new attach is replayed it, ahead of or behind sp-b.
    let mut seen = [follow.next(), follow.next()];
    seen.sort();
    assert_eq!(
        seen,
        ["[sub:s1] gate/r/sp-a rc=0", "[sub:s1] gate/r/sp-b rc=1"]
    );
}

#[test_id(tb93383)]
#[test]
fn after_a_broker_restart_the_client_reconnects_and_holds_the_same_state_values() {
    let mut broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let receiving = world.receive_for("sess-a");
    let bridge = publisher("t", broker.socket());
    bridge.on_connect(|again| {
        again
            .publish(
                spira_pub::Class::State,
                "release/active",
                &json!({"release": "r1"}),
            )
            .unwrap()
    });
    world.ok(&["add", "release/active"]);
    world.ok(&["add", "gate/#"]);
    up(&bridge);
    let receiving = acked(receiving, "[sub:s1] release/active release=r1");

    broker.restart();
    until(
        &mut Subscriber::to(broker.socket(), &["subscriber/concierge"]),
        "up",
    );
    // The republished value is the one already delivered, so the next line is the new topic.
    let gate = publisher("g", broker.socket());
    publish(&gate, "gate/r/sp-a", json!({"rc": 0}));
    let receiving = acked(receiving, "[sub:s2] gate/r/sp-a rc=0");
    world.until_set("gate/r/sp-a", "given", |set| {
        set.contains("\"gate/r/sp-a\":")
    });
    drop(receiving);

    let newcomer = world.receive_for("sess-a");
    publish(&gate, "gate/r/sp-b", json!({"rc": 0}));
    acked(newcomer, "[sub:s2] gate/r/sp-b rc=0");
}

#[test_id(tp8m1pd)]
#[test]
fn a_topic_cleared_while_run_was_away_is_news_when_it_is_said_again() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    let mut first = world.receive_for("sess-a");
    world.ok(&["add", "bead/+/state"]);
    world.ok(&["add", "release/active"]);
    let p = publisher("t", broker.socket());
    for (bead, state) in [("sp-a", "A"), ("sp-b", "B")] {
        publish(&p, &format!("bead/{bead}/state"), json!({"state": state}));
        first = acked(first, &format!("[sub:s1] bead/{bead}/state state={state}"));
        let topic = format!("bead/{bead}/state");
        world.until_set(&topic, "given", |set| {
            set.contains(&format!("\"{topic}\":"))
        });
    }
    drop(first);
    let mut watching = Subscriber::to(broker.socket(), &["subscriber/concierge"]);
    drop(run);
    until(&mut watching, "gone");
    let saved = std::fs::read_to_string(world.set_file()).unwrap();
    assert!(
        saved.contains("bead/sp-a/state"),
        "positive control: {saved}"
    );
    p.clear("bead/sp-a/state").unwrap();
    p.flush(FAILSAFE).unwrap();

    let _again = world.run(broker.socket());
    // Acknowledged after the restart's `up`, whose echo has therefore reached `run` by now.
    world.ok(&["add", "round/#"]);
    let saved = std::fs::read_to_string(world.set_file()).unwrap();
    assert!(
        !saved.contains("bead/sp-a/state") && saved.contains("bead/sp-b/state"),
        "{saved}"
    );
    let again = world.receive_for("sess-a");
    publish(&p, "bead/sp-a/state", json!({"state": "A"}));
    let again = acked(again, "[sub:s1] bead/sp-a/state state=A");
    publish(&p, "bead/sp-b/state", json!({"state": "B"}));
    publish(&p, "release/active", json!({"release": "r1"}));
    acked(again, "[sub:s2] release/active release=r1");
}

/// Waits out one batch of `topic`, so what is published next falls early in a fresh interval.
fn at_the_start_of_an_interval(follow: &Follow, p: &Publisher, topic: &str, value: Value) {
    publish(p, topic, value);
    assert!(follow.next().starts_with("[batch] n=1 since "));
    follow.next();
}

#[test_id(tbhes68)]
#[test]
fn a_batched_subscription_arrives_as_one_block_behind_what_is_delivered_at_once() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let follow = world.follow();
    world.ok(&["add", "bead/+/state", "--batch", "2s"]);
    world.ok(&["add", "release/active"]);
    let p = publisher("t", broker.socket());
    at_the_start_of_an_interval(&follow, &p, "bead/sp-0/state", json!({"state": "WORKING"}));

    for n in 1..=10 {
        publish(&p, "bead/sp-a/state", json!({"state": format!("S{n}")}));
    }
    publish(&p, "release/active", json!({"release": "r1"}));

    assert_eq!(follow.next(), "[sub:s2] release/active release=r1");
    let header = follow.next();
    assert!(header.starts_with("[batch] n=1 since "), "{header}");
    assert_eq!(follow.next(), "[sub:s1] bead/sp-a/state state=S10");
    publish(&p, "release/active", json!({"release": "r2"}));
    assert_eq!(follow.next(), "[sub:s2] release/active release=r2");
}

/// Passes on each write as it was made.
struct Writes(Sender<String>);

impl std::io::Write for Writes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .send(String::from_utf8_lossy(bytes).into_owned())
            .map_err(|_| std::io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test_id(tuc4a3j)]
#[test]
fn follow_writes_a_whole_batch_in_one_write() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let (writes, written) = channel();
    let (notes, noted) = channel();
    let socket = world.dir.join("c/concierge.sock");
    std::thread::spawn(move || {
        spira_sub::client::follow(&socket, &mut Writes(writes), &mut |note| {
            drop(notes.send(note.to_string()))
        })
    });
    assert_eq!(noted.recv_timeout(FAILSAFE).unwrap(), "following");
    let p = publisher("t", broker.socket());
    publish(&p, "bead/sp-a/state", json!({"state": "A"}));
    publish(&p, "bead/sp-b/state", json!({"state": "B"}));

    world.ok(&["add", "bead/+/state", "--batch", "1s"]);

    let mut batch = written.recv_timeout(FAILSAFE).unwrap();
    // The two retained values may straddle a boundary and make two batches of one.
    if batch.starts_with("[batch] n=1 ") {
        assert_eq!(batch.lines().count(), 2, "{batch:?}");
        batch = written.recv_timeout(FAILSAFE).unwrap();
        assert!(
            batch.starts_with("[batch] n=1 ") && batch.lines().count() == 2,
            "{batch:?}"
        );
    } else {
        assert!(
            batch.starts_with("[batch] n=2 ") && batch.lines().count() == 3,
            "{batch:?}"
        );
    }
    assert!(batch.ends_with('\n'), "{batch:?}");
}

#[test_id(tissyg2)]
#[test]
fn set_moves_one_subscription_between_batched_and_at_once_under_the_same_id() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let follow = world.follow();
    assert_eq!(world.ok(&["add", "release/active"]), "s1");
    assert_eq!(world.ok(&["set", "s1", "--batch", "2s"]), "");
    let screen = world.ok(&["list"]);
    assert!(
        screen.contains("s1 release/active")
            && screen.contains("batch 2s")
            && !screen.contains("s2 "),
        "{screen}"
    );
    let p = publisher("t", broker.socket());
    at_the_start_of_an_interval(&follow, &p, "release/active", json!({"release": "r0"}));

    for release in ["r1", "r2", "r3"] {
        publish(&p, "release/active", json!({"release": release}));
    }
    let header = follow.next();
    assert!(header.starts_with("[batch] n=1 since "), "{header}");
    assert_eq!(follow.next(), "[sub:s1] release/active release=r3");

    world.ok(&["set", "s1", "--now"]);
    publish(&p, "release/active", json!({"release": "r4"}));
    assert_eq!(follow.next(), "[sub:s1] release/active release=r4");
    let screen = world.ok(&["list"]);
    assert!(
        screen.contains("s1 release/active")
            && !screen.contains("batch")
            && !screen.contains("s2 "),
        "{screen}"
    );
}

#[test_id(tjpzv51)]
#[test]
fn a_resident_publisher_going_reaches_its_familys_subscriptions() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let bridge = publisher("lc-serve", broker.socket());
    // Before the subscription: a connect that outlived its deadline ends in its own will.
    up(&bridge);
    let follow = world.follow();
    world.ok(&["add", "bead/+/state"]);
    publish(&bridge, "bead/sp-a/state", json!({"state": "WORKING"}));
    assert_eq!(follow.next(), "[sub:s1] bead/sp-a/state state=WORKING");

    drop(bridge);

    assert_eq!(
        follow.next(),
        "[publisher] publisher/lc-serve state=gone — blinds s1"
    );
}

#[test_id(tu4lmxd)]
#[test]
fn a_configured_grace_keeps_a_going_from_the_subscriptions_it_blinds_but_not_from_list() {
    let broker = Broker::up();
    let world = World::configured("", broker.socket(), "3600");
    let _run = world.run(broker.socket());
    let bridge = publisher("lc-serve", broker.socket());
    up(&bridge);
    let follow = world.follow();
    world.ok(&["add", "bead/+/state"]);
    publish(&bridge, "bead/sp-a/state", json!({"state": "WORKING"}));
    assert_eq!(follow.next(), "[sub:s1] bead/sp-a/state state=WORKING");
    // Selects the topic itself, so its raw line says `run` has taken the going.
    // Not `ok`: with no record, these adds warn.
    assert_eq!(world.call(&["add", "publisher/lc-serve"]).0, Some(0));
    assert!(follow
        .next()
        .starts_with("[sub:s2] publisher/lc-serve state=up"));
    assert_eq!(world.call(&["add", "release/active"]).0, Some(0));

    drop(bridge);

    assert!(follow
        .next()
        .starts_with("[sub:s2] publisher/lc-serve state=gone"));
    assert!(
        world.screen().contains("lc-serve gone"),
        "{}",
        world.screen()
    );
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    // With no grace, the presence line for s1 is due at once and goes out ahead of this.
    assert_eq!(follow.next(), "[sub:s3] release/active release=r1");
}

#[test_id(ta6cqp8)]
#[test]
fn a_reconnect_reads_the_record_again_without_an_add() {
    let mut broker = Broker::up();
    let world = World::new(broker.socket());
    record(world.dir.path(), &[("bead/+/state", "")]);
    let _run = world.run(broker.socket());
    let follow = world.follow();
    world.ok(&["add", "bead/+/state"]);
    record(world.dir.path(), &[("bead/+/state", "lc-serve")]);

    broker.restart();
    until(
        &mut Subscriber::to(broker.socket(), &["subscriber/concierge"]),
        "up",
    );
    let bridge = publisher("lc-serve", broker.socket());
    publish(&bridge, "bead/sp-a/state", json!({"state": "WORKING"}));
    assert_eq!(follow.next(), "[sub:s1] bead/sp-a/state state=WORKING");
    drop(bridge);

    assert_eq!(
        follow.next(),
        "[publisher] publisher/lc-serve state=gone — blinds s1"
    );
}

#[test_id(tyjy7g1)]
#[test]
fn a_plain_follow_prints_a_once_line_and_the_subscription_survives_it() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let follow = world.follow();
    world.ok(&["add", "release/active", "--once"]);

    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );

    assert_eq!(follow.next(), "[sub:s1] release/active release=r1");
    let screen = world.screen();
    assert!(
        screen.contains("s1 release/active") && !screen.contains("undelivered"),
        "{screen}"
    );
    let saved = std::fs::read_to_string(world.set_file()).unwrap();
    assert!(
        !saved.contains("delivered"),
        "an observer marks nothing as seen: {saved}"
    );
}

#[test_id(t32stn8)]
#[test]
fn follow_started_before_any_run_waits_for_it_and_then_streams() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let mut command = world.command(&["follow"]);
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = ChildGuard::spawn(&mut command);
    let (stdout, stderr) = child.pipes();
    let follow = Follow {
        _child: child,
        lines: pipe(stdout.unwrap()),
        notes: pipe(stderr.unwrap()),
    };
    follow.noted("waiting for it");

    let _run = world.run(broker.socket());
    follow.noted("following");
    world.ok(&["add", "release/active"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );

    assert_eq!(follow.next(), "[sub:s1] release/active release=r1");
}

#[test_id(t4qgdmo)]
#[test]
fn add_at_is_refused_on_one_line_naming_the_duty_that_replaces_it() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());

    let (code, _, err) = world.call(&["add", "--at", "2999-01-01T00:00:00Z", "--note", "n"]);

    assert_eq!(code, Some(2), "{err}");
    assert!(
        err.trim().lines().count() == 1
            && err.contains("duty add --text \"<what>\" --by <instant>"),
        "{err}"
    );
    assert!(world.ok(&["list"]).contains("no subscriptions"));
}

#[test_id(tcxfl3k)]
#[test]
fn overlapping_filters_each_deliver_a_chatter_message_once() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    let follow = world.follow();
    world.ok(&["add", "progress/+"]);
    world.ok(&["add", "progress/#"]);
    world.ok(&["add", "release/active"]);
    let p = publisher("t", broker.socket());

    p.publish(
        spira_pub::Class::Chatter,
        "progress/sp-a",
        &json!({"note": "compiling"}),
    )
    .unwrap();
    publish(&p, "release/active", json!({"release": "r1"}));

    let seen: Vec<String> = std::iter::repeat_with(|| follow.next())
        .take_while(|l| !l.contains("release/active"))
        .collect();
    assert_eq!(
        seen,
        [
            "[sub:s1] progress/sp-a note=compiling",
            "[sub:s2] progress/sp-a note=compiling"
        ]
    );
}

#[test_id(tgjz3s7)]
#[test]
fn deliveries_subscriptions_and_control_commands_reach_the_metrics_store() {
    let broker = Broker::up();
    let sink = testkit::otlp::Sink::start();
    let world = World::pushing_to(&sink.addr, broker.socket());
    let _run = world.run(broker.socket());
    let receiving = world.receive();
    world.ok(&["add", "release/active"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    let _receiving = acked(receiving, "[sub:s1] release/active release=r1");

    sink.expect(
        &[
            "spira_sub_deliveries",
            "spira_sub_subscriptions",
            "spira_sub_control_commands",
            "spira_sub_undelivered",
        ],
        FAILSAFE,
    );
}

#[test_id(tsbnmw0)]
#[test]
fn a_change_the_set_file_cannot_hold_fails_and_says_what_is_live() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    // A directory where the set file goes: no write can replace it.
    std::fs::create_dir_all(world.set_file().join("in-the-way")).unwrap();

    let (code, _, err) = world.call(&["add", "release/active"]);
    assert!(
        code == Some(1) && err.contains("s1 is live but not saved"),
        "{code:?} {err}"
    );
    let (code, _, err) = world.call(&["drop", "s1"]);
    assert!(
        code == Some(1) && err.contains("s1 is dropped but not saved"),
        "{code:?} {err}"
    );
}

#[test_id(t2zwe28)]
#[test]
fn what_a_receiving_reader_never_acks_is_sent_again_and_only_an_ack_spends_it() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (_run, logged) = world.run_noted(broker.socket());
    let first = world.receive();
    world.add_two_once_to_spend(broker.socket());
    let (first, _) = both(first);
    world.both_are_undelivered();

    drop(first);
    let (mut again, got) = both(world.receive());
    world.both_are_undelivered();
    for delivery in &got {
        again.ack(delivery.seq).unwrap();
    }
    // Acks are taken in order, so once this one is logged the two before it are done.
    again.ack(u64::MAX).unwrap();
    while !logged
        .recv_timeout(FAILSAFE)
        .expect("run never logged the stray ack")
        .contains(&u64::MAX.to_string())
    {}

    let screen = world.ok(&["list"]);
    assert!(
        screen.contains("no subscriptions") && !screen.contains("undelivered"),
        "{screen}"
    );
    let saved = std::fs::read_to_string(world.set_file()).unwrap();
    assert!(
        !saved.contains("release/active") && !saved.contains("bead/sp-a/state"),
        "{saved}"
    );
}

#[test_id(tp9g64m)]
#[test]
fn a_run_restarted_before_the_ack_sends_both_again() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    let first = world.receive();
    world.add_two_once_to_spend(broker.socket());
    let (first, _) = both(first);

    let mut watching = Subscriber::to(broker.socket(), &["subscriber/concierge"]);
    drop(run);
    until(&mut watching, "gone");
    drop(first);
    let _again = world.run(broker.socket());

    let (_second, _) = both(world.receive());
    world.both_are_undelivered();
}

#[test_id(tm8x9iu)]
#[test]
fn a_new_receiving_reader_cuts_off_the_one_before_and_anything_but_an_ack_ends_it() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (_run, logged) = world.run_noted(broker.socket());
    let first = world.receive();
    world.add_two_once_to_spend(broker.socket());
    let (first, _) = both(first);

    let (second, _) = both(world.receive());

    assert_eq!(next_of(first).1, None, "the earlier reader is cut off");
    assert!(world
        .ok(&["list"])
        .replace("\n    ", "")
        .contains("readers 1, undelivered 2"));
    let socket = spira_sub::run::socket_path(&world.dir.join("c"), "concierge");
    let refused = spira_sub::client::call(&socket, &Request::Ack { seq: 1 }).unwrap();
    assert_eq!(
        refused,
        Reply::Refused("ack is sent on the receive stream that carried the delivery".to_string())
    );

    let mut raw = UnixStream::connect(&socket).unwrap();
    writeln!(
        raw,
        "{}",
        serde_json::to_string(&Request::Receive { session: None }).unwrap()
    )
    .unwrap();
    writeln!(raw, r#"{{"cmd":"list"}}"#).unwrap();
    raw.set_read_timeout(Some(FAILSAFE)).unwrap();
    std::io::copy(&mut raw, &mut std::io::sink()).expect("run never closed the stream");
    let named = format!("{:?}", r#"{"cmd":"list"}"#);
    while !logged
        .recv_timeout(FAILSAFE)
        .expect("run never named the line")
        .contains(&named)
    {}
    assert_eq!(next_of(second).1, None);
}

#[test_id(t31om73)]
#[test]
fn a_follow_beside_a_receiver_is_shown_what_is_unacked_and_none_of_it_is_spent_when_that_one_goes()
{
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (_run, logged) = world.run_noted(broker.socket());
    let first = world.receive();
    world.add_two_once_to_spend(broker.socket());
    let (first, _) = both(first);

    let follow = world.follow();

    let mut shown = [follow.next(), follow.next()];
    shown.sort();
    assert_eq!(
        shown,
        [
            "[sub:s1] release/active release=r1",
            "[sub:s2] bead/sp-a/state state=LANDED"
        ]
    );
    drop(first);
    while !logged
        .recv_timeout(FAILSAFE)
        .expect("run never dropped the reader")
        .contains("receiving reader went")
    {}
    let screen = world.screen();
    assert!(
        screen.contains("readers 1")
            && screen.contains("s1 release/active")
            && screen.contains("s2 bead/sp-a/state")
            && !screen.contains("undelivered"),
        "{screen}"
    );
    let (_second, _) = both(world.receive());
}

#[test_id(tz2ltzi)]
#[test]
fn a_follow_attaching_to_the_concierges_standing_filters_is_handed_every_open_condition_ask_mail_and_alarm(
) {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    record(
        world.dir.path(),
        &[
            "watch/+/+",
            "ask/+",
            "mail/concierge/+",
            "alarm/+",
            "round/+/+",
            "session/+/age/+",
            "test/+/red",
        ]
        .map(|family| (family, "")),
    );
    let _run = world.run(broker.socket());
    let p = publisher("t", broker.socket());
    for topic in ["watch/x/all", "ask/sp-a", "mail/concierge/m1", "alarm/k"] {
        publish(&p, topic, json!({"n": 1}));
    }
    // The retained values of the first four precede the later adds' acks, so `run` holds them
    // before any reader is there.
    for filter in [
        "watch/#",
        "ask/#",
        "mail/concierge/#",
        "alarm/#",
        "round/#",
        "session/+/age/#",
        "test/+/red",
    ] {
        world.ok(&["add", filter]);
    }

    let follow = world.start_follow(&["follow", "--as", "concierge"]);

    let mut seen: Vec<String> = (0..4).map(|_| follow.next()).collect();
    seen.sort();
    assert_eq!(
        seen,
        [
            "[sub:s1] watch/x/all n=1",
            "[sub:s2] ask/sp-a n=1",
            "[sub:s3] mail/concierge/m1 n=1",
            "[sub:s4] alarm/k n=1"
        ]
    );
}

/// The row the live proof recorded for one channel event, with its `seq` and session id slotted.
const CHANNEL_ROW: &str = include_str!("fixtures/channel-row.json");

fn channel_row(seq: &str, session: &str) -> String {
    assert!(CHANNEL_ROW.contains("@SEQ@") && CHANNEL_ROW.contains("@SESSION@"));
    CHANNEL_ROW
        .trim_end()
        .replace("@SEQ@", seq)
        .replace("@SESSION@", session)
}

/// The row the client records for a delivery it takes in the middle of a turn, slotted alike.
const QUEUED_ROW: &str = include_str!("fixtures/queued-command-row.json");

fn queued_command_row(seq: &str, session: &str) -> String {
    assert!(QUEUED_ROW.contains("@SEQ@") && QUEUED_ROW.contains("@SESSION@"));
    QUEUED_ROW
        .trim_end()
        .replace("@SEQ@", seq)
        .replace("@SESSION@", session)
}

/// The command and arguments the shipped plugin declares for its server.
fn shipped_server() -> Command {
    let path = testkit::manifest_dir().join("../spira/claude-plugins/spira-sub/.mcp.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let declared: Value = serde_json::from_str(&text).unwrap();
    let servers = declared["mcpServers"].as_object().unwrap();
    assert_eq!(servers.len(), 1, "{declared}");
    let server = &servers["spira-sub"];
    assert!(
        !text.contains("\"/"),
        "the cached copy must name no path: {text}"
    );
    let mut command = Command::new(server["command"].as_str().unwrap());
    command.args(
        server["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a.as_str().unwrap()),
    );
    command
}

impl World {
    /// Records `session` as the Concierge's, as the session-start hook does.
    fn record_session(&self, session: &str) {
        std::fs::create_dir_all(self.dir.join("run")).unwrap();
        std::fs::write(
            self.dir.join("run/concierge-session"),
            format!("{session}\n{}\n", self.dir.display()),
        )
        .unwrap();
    }

    fn transcript(&self, session: &str) -> PathBuf {
        self.dir.join(format!("projects/-brain/{session}.jsonl"))
    }

    fn append(&self, session: &str, row: &str) {
        let path = self.transcript(session);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(format!("{row}\n").as_bytes()).unwrap();
    }

    /// `spira-sub channel` with a fake MCP client that has initialized it.
    fn channel(&self, env: &[(&str, &str)]) -> Channel {
        let mut command = self.command(&["channel"]);
        command.envs(env.iter().copied());
        Channel::initialize(command)
    }

    /// The server the shipped plugin declares, started as the client starts it: its command
    /// found on `PATH`, here the built binary's directory.
    fn shipped_channel(&self, env: &[(&str, &str)]) -> Channel {
        let mut command = shipped_server();
        let bin = testkit::bin_exe("spira-sub");
        command
            .env_clear()
            .envs(self.env.clone())
            .env("PATH", Path::new(&bin).parent().unwrap())
            .envs(env.iter().copied());
        Channel::initialize(command)
    }

    /// A channel that is the Concierge's, past the greeting its attach is sent; with that seq.
    fn concierge(&self) -> (Channel, String) {
        let channel = self.channel(&[("SPIRA_CONCIERGE", "1")]);
        let greeting = channel.delivery();
        assert!(
            greeting.content.contains("channel attached"),
            "{greeting:?}"
        );
        (channel, greeting.seq)
    }

    /// Blocks until the set file no longer holds `what`: `run` has spent it.
    fn until_spent(&self, what: &str) {
        self.until_set(what, "spent", |set| !set.contains(what));
    }

    /// Blocks until a write of the set file satisfies `done`.
    fn until_set(&self, what: &str, becoming: &str, done: impl Fn(&str) -> bool) {
        let mut watch = inotify::Inotify::init().unwrap();
        watch
            .watches()
            .add(self.dir.join("c"), inotify::WatchMask::MOVED_TO)
            .unwrap();
        let mut buffer = [0u8; 4096];
        while !done(&std::fs::read_to_string(self.set_file()).unwrap()) {
            let fd = std::os::fd::AsRawFd::as_raw_fd(&watch);
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd that lives across the call.
            let ready =
                unsafe { libc::poll(&mut poll, 1, i32::try_from(FAILSAFE.as_millis()).unwrap()) };
            assert_eq!(ready, 1, "{what} was never {becoming}");
            let _ = watch.read_events(&mut buffer).unwrap().count();
        }
    }

    /// The `list` screen, unwrapped.
    fn screen(&self) -> String {
        self.ok(&["list"]).replace("\n    ", "")
    }
}

/// The channel server, killed if a test leaves it running.
struct Server(std::process::Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Channel {
    child: Server,
    stdin: Option<std::process::ChildStdin>,
    lines: Receiver<String>,
    notes: Receiver<String>,
    initialized: Value,
}

impl Channel {
    fn initialize(mut command: Command) -> Channel {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = Server(command.spawn().unwrap());
        let lines = pipe(child.0.stdout.take().unwrap());
        let notes = pipe(child.0.stderr.take().unwrap());
        let mut stdin = child.0.stdin.take().unwrap();
        for message in [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25", "capabilities": {}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        ] {
            writeln!(stdin, "{message}").unwrap();
        }
        let mut channel = Channel {
            child,
            stdin: Some(stdin),
            lines,
            notes,
            initialized: Value::Null,
        };
        channel.initialized = channel.message();
        channel
    }
}

#[derive(Debug)]
struct Pushed {
    seq: String,
    sub: String,
    content: String,
}

impl Channel {
    /// The next line on stdout, which carries nothing but JSON-RPC.
    fn message(&self) -> Value {
        let line = self.lines.recv_timeout(FAILSAFE).unwrap_or_else(|e| {
            panic!(
                "the channel said nothing: {e}; stderr: {:?}",
                self.notes.try_iter().collect::<Vec<_>>()
            )
        });
        let message: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line:?} on stdout: {e}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
        message
    }

    /// The next channel notification.
    fn delivery(&self) -> Pushed {
        let message = self.message();
        assert_eq!(
            message["method"], "notifications/claude/channel",
            "{message}"
        );
        let text = |v: &Value| {
            v.as_str()
                .unwrap_or_else(|| panic!("not a string in {message}"))
                .to_string()
        };
        let params = &message["params"];
        Pushed {
            seq: text(&params["meta"]["seq"]),
            sub: text(&params["meta"]["sub"]),
            content: text(&params["content"]),
        }
    }

    fn noted(&self, what: &str) -> String {
        loop {
            let note = self
                .notes
                .recv_timeout(FAILSAFE)
                .unwrap_or_else(|e| panic!("the channel never said {what:?}: {e}"));
            if note.contains(what) {
                return note;
            }
        }
    }

    /// Closes stdin and returns the exit code, once the pipes have ended.
    fn close(mut self) -> Option<i32> {
        drop(self.stdin.take());
        loop {
            match self.lines.recv_timeout(FAILSAFE) {
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(e) => panic!("the channel outlived its stdin: {e}"),
            }
        }
        self.child.0.wait().unwrap().code()
    }
}

#[test_id(tb06rf5)]
#[test]
fn a_publish_reaches_the_concierge_session_as_one_channel_notification_with_its_seq() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    let _run = world.run(broker.socket());
    let (channel, greeting) = world.concierge();
    assert_eq!(
        channel.initialized["result"]["capabilities"],
        json!({"experimental": {"claude/channel": {}}})
    );

    world.ok(&["add", "release/active", "--once"]);

    let pushed = channel.delivery();
    assert_eq!(
        (pushed.sub.as_str(), pushed.content.as_str()),
        ("s1", "[sub:s1] release/active release=r1")
    );
    assert!(
        pushed.seq.parse::<u64>().is_ok() && pushed.seq != greeting,
        "{pushed:?}"
    );
}

#[test_id(tk0taoy)]
#[test]
fn the_shipped_plugins_server_feeds_the_concierge_and_attaches_nothing_elsewhere() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let (_run, logged) = world.run_noted(broker.socket());
    let inside = world.shipped_channel(&[("SPIRA_CONCIERGE", "1")]);
    assert_eq!(
        inside.initialized["result"]["capabilities"],
        json!({"experimental": {"claude/channel": {}}})
    );
    assert!(inside.delivery().content.contains("channel attached"));
    world.ok(&["add", "release/active", "--once"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    assert_eq!(
        inside.delivery().content,
        "[sub:s1] release/active release=r1"
    );
    assert_eq!(inside.close(), Some(0));
    while !logged
        .recv_timeout(FAILSAFE)
        .expect("run never dropped the reader")
        .contains("receiving reader went")
    {}

    let outside = world.shipped_channel(&[]);

    assert!(
        outside.initialized["result"]["capabilities"]
            .get("experimental")
            .is_none(),
        "{}",
        outside.initialized
    );
    outside.noted("no delivery is taken");
    assert!(world.screen().contains("readers 0"), "{}", world.screen());
    assert_eq!(outside.close(), Some(0));
}

#[test_id(tgna6wj)]
#[test]
fn only_the_transcripts_channel_row_spends_a_delivery_and_a_user_row_quoting_it_does_not() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    world.append("sess-a", &channel_row("0", "sess-a"));
    let _run = world.run(broker.socket());
    let (channel, _) = world.concierge();
    let p = publisher("t", broker.socket());
    world.ok(&["add", "release/active", "--once"]);
    publish(&p, "release/active", json!({"release": "r1"}));
    let quoted = channel.delivery();
    world.ok(&["add", "bead/sp-a/state", "--once"]);
    publish(&p, "bead/sp-a/state", json!({"state": "LANDED"}));
    let barrier = channel.delivery();

    // The recorded row in every byte but who it came from: text a person typed.
    let mut typed: Value = serde_json::from_str(&channel_row(&quoted.seq, "sess-a")).unwrap();
    typed["origin"] = json!({"kind": "human"});
    typed["isMeta"] = json!(false);
    typed["message"]["content"] = json!(format!(
        "<channel source=\"plugin:spira-sub:spira-sub\" seq=\"{}\">\n{}\n</channel>",
        quoted.seq, quoted.content
    ));
    world.append("sess-a", &typed.to_string());
    let offset = std::fs::metadata(world.transcript("sess-a")).unwrap().len();
    world.append("sess-a", "this is not JSON");
    // Acks are taken in order, so once this later one is spent an earlier one would have been.
    world.append("sess-a", &channel_row(&barrier.seq, "sess-a"));

    let note = channel.noted("not a transcript row");
    assert!(note.contains(&format!("byte {offset}")), "{note}");
    world.until_spent("bead/sp-a/state");
    let screen = world.screen();
    assert!(
        screen.contains("s1 release/active") && screen.contains("once, 1 undelivered"),
        "{screen}"
    );

    world.append("sess-a", &channel_row(&quoted.seq, "sess-a"));

    world.until_spent("release/active");
    assert!(world.screen().contains("no subscriptions"));
}

#[test_id(twy2zxn)]
#[test]
fn a_delivery_taken_mid_turn_is_spent_by_its_queued_command_row_and_not_by_being_enqueued() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    world.append("sess-a", &channel_row("0", "sess-a"));
    let _run = world.run(broker.socket());
    let (channel, _) = world.concierge();
    let p = publisher("t", broker.socket());
    world.ok(&["add", "release/active", "--once"]);
    publish(&p, "release/active", json!({"release": "r1"}));
    let mid_turn = channel.delivery();
    world.ok(&["add", "bead/sp-a/state", "--once"]);
    publish(&p, "bead/sp-a/state", json!({"state": "LANDED"}));
    let barrier = channel.delivery();

    let content = format!(
        "<channel source=\"plugin:spira-sub:spira-sub\" seq=\"{}\">\n{}\n</channel>",
        mid_turn.seq, mid_turn.content
    );
    let enqueue = json!({"type": "queue-operation", "operation": "enqueue", "sessionId": "sess-a", "content": content});
    world.append("sess-a", &enqueue.to_string());
    // Acks are taken in order, so once this later one is spent an earlier one would have been.
    world.append("sess-a", &channel_row(&barrier.seq, "sess-a"));

    world.until_spent("bead/sp-a/state");
    let screen = world.screen();
    assert!(
        screen.contains("s1 release/active") && screen.contains("once, 1 undelivered"),
        "{screen}"
    );

    world.append("sess-a", &queued_command_row(&mid_turn.seq, "sess-a"));

    world.until_spent("release/active");
    assert!(world.screen().contains("no subscriptions"));
}

#[test_id(txh8zax)]
#[test]
fn outside_the_concierge_no_channel_is_declared_and_no_delivery_is_taken() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let _run = world.run(broker.socket());
    let outside = world.channel(&[]);
    assert!(
        outside.initialized["result"]["capabilities"]
            .get("experimental")
            .is_none(),
        "{}",
        outside.initialized
    );
    outside.noted("SPIRA_CONCIERGE");

    world.ok(&["add", "release/active", "--once"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );

    let screen = world.screen();
    assert!(
        screen.contains("readers 0") && screen.contains("s1 release/active"),
        "{screen}"
    );
    let (inside, _) = world.concierge();
    assert_eq!(
        inside.delivery().content,
        "[sub:s1] release/active release=r1"
    );
    assert_eq!(outside.close(), Some(0));
}

#[test_id(tqvzuzw)]
#[test]
fn hello_sends_a_channel_attached_event_that_stays_unacked_until_its_row_and_needs_a_reader() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let _run = world.run(broker.socket());
    let (code, _, err) = world.call(&["hello"]);
    assert!(
        code == Some(1) && err.contains("no acking reader attached to concierge"),
        "{code:?} {err}"
    );
    let _follow = world.follow();
    let (code, _, err) = world.call(&["hello"]);
    assert!(
        code == Some(1) && err.contains("no acking reader attached"),
        "a follow does not ack: {code:?} {err}"
    );

    let (channel, attached) = world.concierge();
    world.ok(&["hello"]);
    let hello = channel.delivery();
    assert!(
        hello.content.contains("channel attached") && hello.seq != attached,
        "{hello:?}"
    );

    let p = publisher("t", broker.socket());
    let spend = |filter: &str, value: Value| {
        world.ok(&["add", filter, "--once"]);
        publish(&p, filter, value);
        let barrier = channel.delivery();
        world.append("sess-a", &channel_row(&barrier.seq, "sess-a"));
        world.until_spent(filter);
    };
    world.append("sess-a", &channel_row(&attached, "sess-a"));
    // Only the greetings stay held.
    spend("release/active", json!({"release": "r1"}));
    assert!(
        world
            .screen()
            .lines()
            .next()
            .unwrap()
            .ends_with("undelivered 1"),
        "{}",
        world.screen()
    );

    world.append("sess-a", &channel_row(&hello.seq, "sess-a"));
    spend("bead/sp-a/state", json!({"state": "LANDED"}));
    assert!(
        !world.screen().contains("undelivered"),
        "{}",
        world.screen()
    );
}

#[test_id(ty4bqep)]
#[test]
fn a_new_recorded_session_is_followed_even_before_its_transcript_exists() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    world.append("sess-a", &channel_row("0", "sess-a"));
    let _run = world.run(broker.socket());
    let (channel, _) = world.concierge();

    world.record_session("sess-b");
    world.ok(&["add", "release/active", "--once"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    let pushed = channel.delivery();
    world.append("sess-b", &channel_row(&pushed.seq, "sess-b"));

    world.until_spent("release/active");
}

#[test_id(ttjs0eq)]
#[test]
fn closing_stdin_ends_the_channel_and_what_it_had_not_acked_waits_again() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let (_run, logged) = world.run_noted(broker.socket());
    let (channel, _) = world.concierge();
    world.ok(&["add", "release/active", "--once"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    channel.delivery();
    assert!(world.screen().contains("once, 1 undelivered"));

    assert_eq!(channel.close(), Some(0));

    while !logged
        .recv_timeout(FAILSAFE)
        .expect("run never dropped the reader")
        .contains("receiving reader went")
    {}
    let screen = world.screen();
    assert!(
        screen.contains("readers 0")
            && screen.contains("s1 release/active")
            && !screen.contains("undelivered"),
        "{screen}"
    );
}

#[test_id(t0pu7nh)]
#[test]
fn a_channel_waits_out_a_restarted_run_and_is_sent_what_it_had_not_acked_again() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let (channel, first) = {
        let channel = world.channel(&[("SPIRA_CONCIERGE", "1")]);
        channel.noted("waiting for it");
        let run = world.run(broker.socket());
        channel.delivery();
        world.ok(&["add", "release/active", "--once"]);
        publish(
            &publisher("t", broker.socket()),
            "release/active",
            json!({"release": "r1"}),
        );
        let first = channel.delivery();
        let mut watching = Subscriber::to(broker.socket(), &["subscriber/concierge"]);
        drop(run);
        until(&mut watching, "gone");
        (channel, first)
    };

    let _again = world.run(broker.socket());

    assert!(channel.delivery().content.contains("channel attached"));
    let replayed = channel.delivery();
    assert_eq!(replayed.content, first.content);
    assert!(
        replayed.seq > first.seq,
        "a seq is not used twice: {first:?} {replayed:?}"
    );
}

const STANDING: [&str; 3] = ["ask/sp-a", "mail/concierge/m1", "watch/transitions/all"];

/// [`STANDING`] published to the Concierge's three filters, and a channel for `session` that
/// has been sent all of it and acked it, its greeting too.
fn a_session_that_has_acked_the_standing_values(
    world: &World,
    p: &Publisher,
    session: &str,
) -> Channel {
    for filter in ["ask/#", "mail/concierge/#", "watch/transitions/#"] {
        assert_eq!(world.call(&["add", filter]).0, Some(0));
    }
    let (channel, greeting) = world.concierge();
    world.append(session, &channel_row(&greeting, session));
    for topic in STANDING {
        publish(p, topic, json!({"n": 1}));
        let pushed = channel.delivery();
        world.append(session, &channel_row(&pushed.seq, session));
    }
    // Acks are taken in order, so the last digest written means all four were taken.
    for topic in STANDING {
        world.until_set(topic, "given", |set| set.contains(&format!("\"{topic}\":")));
    }
    assert!(
        !world.screen().contains("undelivered"),
        "{}",
        world.screen()
    );
    channel
}

/// What `channel` is sent behind its greeting and ahead of a value published only now, sorted.
fn sent_on_attach(channel: &Channel, p: &Publisher) -> Vec<String> {
    publish(p, "ask/sp-marker", json!({"n": 2}));
    let mut sent: Vec<String> = std::iter::repeat_with(|| channel.delivery().content)
        .take_while(|c| !c.contains("ask/sp-marker"))
        .collect();
    sent.sort();
    sent
}

#[test_id(t01pqrf)]
#[test]
fn a_channel_for_a_new_session_is_sent_every_standing_value_an_earlier_session_acked() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let _run = world.run(broker.socket());
    let p = publisher("t", broker.socket());
    let first = a_session_that_has_acked_the_standing_values(&world, &p, "sess-a");
    assert_eq!(first.close(), Some(0));

    world.record_session("sess-b");
    let (rotated, _) = world.concierge();

    assert_eq!(
        sent_on_attach(&rotated, &p),
        [
            "[sub:s1] ask/sp-a n=1",
            "[sub:s2] mail/concierge/m1 n=1",
            "[sub:s3] watch/transitions/all n=1"
        ]
    );
}

#[test_id(t4i8bfj)]
#[test]
fn a_channel_attached_again_for_the_same_session_is_sent_nothing_it_acked() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-b");
    let _run = world.run(broker.socket());
    let p = publisher("t", broker.socket());
    let first = a_session_that_has_acked_the_standing_values(&world, &p, "sess-b");
    assert_eq!(first.close(), Some(0));

    let (again, _) = world.concierge();

    assert_eq!(sent_on_attach(&again, &p), Vec::<String>::new());
}

/// A channel for `sess-a` that has acked [`STANDING`] and is waiting out a `run` restart,
/// during which `recorded` becomes the session. Returns what it is sent once `run` is back.
fn sent_after_a_restart(recorded: &str) -> Vec<String> {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let run = world.run(broker.socket());
    let p = publisher("t", broker.socket());
    let channel = a_session_that_has_acked_the_standing_values(&world, &p, "sess-a");
    let mut watching = Subscriber::to(broker.socket(), &["subscriber/concierge"]);
    drop(run);
    until(&mut watching, "gone");
    world.record_session(recorded);

    let _again = world.run(broker.socket());

    assert!(channel.delivery().content.contains("channel attached"));
    // Acknowledged after the restart's own subscribes, so the retained values have reached `run`.
    assert_eq!(world.call(&["add", "round/#"]).0, Some(0));
    sent_on_attach(&channel, &p)
}

#[test_id(thd9fc2)]
#[test]
fn a_channel_waiting_out_a_restarted_run_is_sent_nothing_it_acked() {
    assert_eq!(sent_after_a_restart("sess-a"), Vec::<String>::new());
}

/// A `PATH` whose `spira-sub` is a link into the active release, as an install lays it out.
impl World {
    /// Puts a new copy of the built binary in `release` and makes it the active one; its path.
    fn activate(&self, release: &str) -> PathBuf {
        let dir = self.dir.join(release);
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("spira-sub");
        // A child writes the copy, so no fork in this process holds it open when it is run.
        assert!(Command::new("cp")
            .arg(testkit::bin_exe("spira-sub"))
            .arg(&copy)
            .status()
            .unwrap()
            .success());
        self.point_at(&copy);
        copy.canonicalize().unwrap()
    }

    fn point_at(&self, target: &Path) {
        let bin = self.dir.join("path");
        std::fs::create_dir_all(&bin).unwrap();
        std::os::unix::fs::symlink(target, bin.join("next")).unwrap();
        std::fs::rename(bin.join("next"), bin.join("spira-sub")).unwrap();
    }

    /// The Concierge's channel, started by name from that `PATH`, as the client starts it.
    fn installed_channel(&self) -> Command {
        let mut command = shipped_server();
        command.env_clear().envs(self.env.clone());
        command
            .env("PATH", self.dir.join("path"))
            .env("SPIRA_CONCIERGE", "1");
        command
    }
}

fn exe_of(pid: u32) -> PathBuf {
    std::fs::read_link(
        Path::new(system_paths::PROC)
            .join(pid.to_string())
            .join("exe"),
    )
    .unwrap()
}

impl Channel {
    fn answers_ping(&mut self, id: u64) {
        writeln!(
            self.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": "ping"})
        )
        .unwrap();
        assert_eq!(
            self.message(),
            json!({"jsonrpc": "2.0", "id": id, "result": {}})
        );
    }
}

#[test_id(txhyymn)]
#[test]
fn a_channel_takes_up_each_newly_activated_binary_in_the_same_mcp_session() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let first = world.activate("release-a");
    let mut run = world.run(broker.socket());
    let p = publisher("t", broker.socket());
    assert_eq!(world.call(&["add", "ask/#"]).0, Some(0));
    let mut channel = Channel::initialize(world.installed_channel());
    let greeting = channel.delivery();
    world.append("sess-a", &channel_row(&greeting.seq, "sess-a"));
    let pid = channel.child.0.id();
    assert_eq!(exe_of(pid), first);

    // The second activation shows the successor still resolves the command, not its own path.
    for (n, release) in [(1, "release-b"), (2, "release-c")] {
        let acked = format!("ask/sp-acked{n}");
        publish(&p, &acked, json!({"n": n}));
        let pushed = channel.delivery();
        world.append("sess-a", &channel_row(&pushed.seq, "sess-a"));
        world.until_set(&acked, "given", |set| {
            set.contains(&format!("\"{acked}\":"))
        });
        let newer = world.activate(release);
        stop_run(broker.socket(), run);
        publish(&p, &format!("ask/sp-missed{n}"), json!({"n": n}));

        run = world.run(broker.socket());

        let greeting = channel.delivery();
        assert!(
            greeting.content.contains("channel attached"),
            "{greeting:?}"
        );
        world.append("sess-a", &channel_row(&greeting.seq, "sess-a"));
        assert_eq!((channel.child.0.id(), exe_of(pid)), (pid, newer));
        let missed = channel.delivery();
        assert_eq!(missed.content, format!("[sub:s1] ask/sp-missed{n} n={n}"));
        channel.answers_ping(100 + n);
        world.append("sess-a", &channel_row(&missed.seq, "sess-a"));
        world.caught_up();
        publish(&p, "ask/sp-marker", json!({"n": n}));
        let marker = channel.delivery();
        assert!(
            marker.content.contains("ask/sp-marker"),
            "something acked was sent again: {marker:?}"
        );
        world.append("sess-a", &channel_row(&marker.seq, "sess-a"));
        world.until_set("ask/sp-marker", "given", |set| {
            !world.screen().contains("undelivered") && set.contains("\"ask/sp-marker\":")
        });
    }
    assert_eq!(channel.close(), Some(0));
}

#[test_id(t1wtovg)]
#[test]
fn a_channel_that_cannot_run_the_active_binary_says_why_and_keeps_serving() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let first = world.activate("release-a");
    let run = world.run(broker.socket());
    let mut channel = Channel::initialize(world.installed_channel());
    channel.delivery();
    let older = world.dir.join("older");
    let probes = world.dir.join("probes");
    testkit::write_exe(
        &older,
        &format!(
            "#!/bin/sh\necho probed >> '{}'\necho 'usage: spira-sub channel [--as <name>]'\n",
            probes.display()
        ),
    );
    world.point_at(&older);
    stop_run(broker.socket(), run);
    channel.noted("does not take --resumed");

    let _again = world.run(broker.socket());

    assert!(channel.delivery().content.contains("channel attached"));
    assert_eq!(exe_of(channel.child.0.id()), first);
    channel.answers_ping(2);
    assert_eq!(
        std::fs::read_to_string(probes).unwrap(),
        "probed\n",
        "one wait, however often it tries, judges a binary once"
    );
    assert_eq!(channel.close(), Some(0));
}

/// Whether the process ignores SIGPIPE, as the kernel reports it.
fn ignores_sigpipe(pid: u32) -> bool {
    let status = std::fs::read_to_string(
        Path::new(system_paths::PROC)
            .join(pid.to_string())
            .join("status"),
    )
    .unwrap();
    let mask = status
        .lines()
        .find_map(|l| l.strip_prefix("SigIgn:"))
        .expect("a SigIgn line");
    u64::from_str_radix(mask.trim(), 16).unwrap() & (1 << (libc::SIGPIPE - 1)) != 0
}

#[test_id(txnlflp)]
#[test]
fn a_failed_exec_and_a_command_that_no_longer_resolves_leave_the_channel_serving() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let first = world.activate("release-a");
    let run = world.run(broker.socket());
    let mut channel = Channel::initialize(world.installed_channel());
    channel.delivery();
    // Passes the probe and removes itself, so there is nothing left to exec.
    let vanishing = world.dir.join("vanishing");
    testkit::write_exe(
        &vanishing,
        &format!(
            "#!/bin/sh\necho -- --resumed\n{}/rm \"$0\"\n",
            system_paths::BIN
        ),
    );
    world.point_at(&vanishing);
    stop_run(broker.socket(), run);
    channel.noted("cannot exec");

    let _again = world.run(broker.socket());

    channel.noted("is not on PATH");
    assert!(channel.delivery().content.contains("channel attached"));
    let pid = channel.child.0.id();
    assert_eq!(exe_of(pid), first);
    assert!(
        ignores_sigpipe(pid),
        "a write to a closed pipe would kill the channel"
    );
    channel.answers_ping(2);
    assert_eq!(channel.close(), Some(0));
}

/// The bytes waiting in the pipe `fd` reads.
fn waiting_in(fd: std::os::fd::RawFd) -> usize {
    let mut waiting: libc::c_int = 0;
    // SAFETY: FIONREAD writes one int, to one that lives across the call.
    assert_eq!(unsafe { libc::ioctl(fd, libc::FIONREAD, &mut waiting) }, 0);
    usize::try_from(waiting).unwrap()
}

#[test_id(tva9vh5)]
#[test]
fn requests_in_flight_as_the_channel_switches_binaries_are_each_answered_once() {
    const PINGS: u64 = 2000;
    const REPLY_PIPE: usize = 4096;
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    world.activate("release-a");
    let run = world.run(broker.socket());
    let mut command = world.installed_channel();
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = Server(command.spawn().unwrap());
    let (pid, notes) = (child.0.id(), pipe(child.0.stderr.take().unwrap()));
    let mut stdin = child.0.stdin.take().unwrap();
    let stdout = child.0.stdout.take().unwrap();
    let replies = std::os::fd::AsRawFd::as_raw_fd(&stdout);
    // SAFETY: resizes a pipe this test owns.
    assert_eq!(
        unsafe { libc::fcntl(replies, libc::F_SETPIPE_SZ, REPLY_PIPE as libc::c_int) },
        REPLY_PIPE as libc::c_int
    );
    // Passes on the handshake's two lines, then reads no more until released.
    let (release, released) = channel::<()>();
    let (tx, lines) = channel();
    std::thread::spawn(move || {
        let mut read = BufReader::new(stdout).lines().map_while(Result::ok);
        read.by_ref().take(2).try_for_each(|l| tx.send(l).ok());
        let _ = released.recv();
        read.try_for_each(|l| tx.send(l).ok());
    });
    writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}})).unwrap();
    writeln!(
        stdin,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .unwrap();
    for _ in 0..2 {
        lines.recv_timeout(FAILSAFE).expect("no handshake");
    }
    let burst: String = (1..=PINGS)
        .map(|id| {
            format!(
                "{}\n",
                json!({"jsonrpc": "2.0", "id": id, "method": "ping"})
            )
        })
        .collect();
    let writer = std::thread::spawn(move || {
        stdin.write_all(burst.as_bytes()).unwrap();
        stdin
    });
    // A full reply pipe holds the channel in the middle of the requests it has read.
    let (full, filled) = channel();
    std::thread::spawn(move || {
        while waiting_in(replies) < REPLY_PIPE - 64 {
            std::thread::yield_now();
        }
        full.send(())
    });
    filled
        .recv_timeout(FAILSAFE)
        .expect("the replies never filled the pipe");
    let newer = world.activate("release-b");
    stop_run(broker.socket(), run);
    while !notes
        .recv_timeout(FAILSAFE)
        .expect("the channel never said it was switching")
        .contains("switching to")
    {}

    release.send(()).unwrap();
    let _again = world.run(broker.socket());

    let mut stdin = writer.join().unwrap();
    let mut answered = std::collections::BTreeMap::new();
    let (mut greeted, mut last_asked) = (false, false);
    loop {
        let line = lines
            .recv_timeout(FAILSAFE)
            .unwrap_or_else(|e| panic!("{e} with {} of {PINGS} answered", answered.len()));
        let message: Value =
            serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line:?} on stdout: {e}"));
        assert!(
            message.get("error").is_none(),
            "a request arrived in pieces: {message}"
        );
        match message["id"].as_u64() {
            Some(id) if id > PINGS => break,
            Some(id) => *answered.entry(id).or_insert(0) += 1,
            None => greeted = true,
        }
        if greeted && !last_asked {
            writeln!(
                stdin,
                "{}",
                json!({"jsonrpc": "2.0", "id": PINGS + 1, "method": "ping"})
            )
            .unwrap();
            last_asked = true;
        }
    }
    assert_eq!(
        answered.into_iter().collect::<Vec<_>>(),
        (1..=PINGS).map(|id| (id, 1)).collect::<Vec<_>>()
    );
    assert_eq!(exe_of(pid), newer);
}

#[test_id(tqv0gq6)]
#[test]
fn a_channel_names_the_session_recorded_when_it_attaches_again_not_when_it_started() {
    assert_eq!(
        sent_after_a_restart("sess-b"),
        [
            "[sub:s1] ask/sp-a n=1",
            "[sub:s2] mail/concierge/m1 n=1",
            "[sub:s3] watch/transitions/all n=1"
        ]
    );
}

#[test_id(toaf7j8)]
#[test]
fn a_newer_channel_takes_over_and_the_one_before_stands_down_instead_of_taking_it_back() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    let _run = world.run(broker.socket());
    let (older, _) = world.concierge();

    let (newer, _) = world.concierge();

    older.noted("not attaching again");
    world.ok(&["add", "release/active", "--once"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    assert_eq!(
        newer.delivery().sub,
        "s1",
        "had the older one come back, a greeting would be first"
    );
    assert_eq!(older.close(), Some(0));
}

#[test_id(twuwn1w)]
#[test]
fn a_clear_while_a_delivery_is_unacked_moves_the_watch_to_the_new_sessions_transcript() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    for session in ["sess-a", "sess-b"] {
        world.append(session, &channel_row("0", session));
    }
    let _run = world.run(broker.socket());
    let (channel, _) = world.concierge();
    world.ok(&["add", "release/active", "--once"]);
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    let pushed = channel.delivery();

    world.record_session("sess-b");
    world.append("sess-b", &channel_row(&pushed.seq, "sess-b"));

    world.until_spent("release/active");
}

#[test_id(tgjpbjf)]
#[test]
fn the_concierges_channel_is_refused_by_name_when_the_transcript_root_is_not_configured() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (_, toml) = world
        .env
        .iter()
        .find(|(name, _)| *name == "SPIRA_TOML")
        .unwrap();
    spira_config::unset_paths_in_file(Path::new(toml), &["spira.token_projects"]).unwrap();

    let out = world
        .command(&["channel"])
        .env("SPIRA_CONCIERGE", "1")
        .output()
        .unwrap();

    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.code() == Some(2) && err.to_ascii_lowercase().contains("token_projects"),
        "{:?} {err}",
        out.status.code()
    );
}

#[test_id(t1b750y)]
#[test]
fn an_ack_on_the_receive_stream_files_mail_where_the_configured_keys_say() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (_, toml) = world
        .env
        .iter()
        .find(|(name, _)| *name == "SPIRA_TOML")
        .unwrap();
    let root = world.dir.join("post");
    spira_config::set_paths_in_file(
        Path::new(toml),
        &[
            ("spira.mail", root.to_str().unwrap()),
            ("spira.mail_readers", "clerk="),
        ],
    )
    .unwrap();
    mail::maildir::mail_ensure(&root.join("clerk")).unwrap();
    std::fs::write(root.join("clerk/new/m1"), "msg").unwrap();
    let _run = world.run(broker.socket());
    let (code, _, err) = world.call(&["add", "mail/clerk/+"]);
    assert_eq!(code, Some(0), "{err}");
    let mut reader = world.receive();
    let mut filed = inotify::Inotify::init().unwrap();
    filed
        .watches()
        .add(root.join("clerk/cur"), inotify::WatchMask::MOVED_TO)
        .unwrap();
    publish(
        &publisher("t", broker.socket()),
        "mail/clerk/m1",
        json!({"subject": "hi"}),
    );

    let delivery = reader.next().expect("the mail is delivered");
    reader.ack(delivery.seq).unwrap();

    let (moved, filing) = channel();
    std::thread::spawn(move || moved.send(filed.read_events_blocking(&mut [0u8; 4096]).map(drop)));
    filing
        .recv_timeout(FAILSAFE)
        .expect("nothing was filed into cur/")
        .unwrap();
    assert!(root.join("clerk/cur/m1:2,S").is_file() && !root.join("clerk/new/m1").exists());
}

#[test_id(tjrfzdj)]
#[test]
fn run_is_refused_by_name_when_a_key_that_files_acked_mail_is_not_configured() {
    let broker = Broker::up();
    for key in ["mail", "mail_readers"] {
        let world = World::new(broker.socket());
        let (_, toml) = world
            .env
            .iter()
            .find(|(name, _)| *name == "SPIRA_TOML")
            .unwrap();
        spira_config::unset_paths_in_file(Path::new(toml), &[&format!("spira.{key}")]).unwrap();
        // Held here, so a `run` that did not refuse exits on it instead of serving for ever.
        std::fs::create_dir_all(world.dir.join("c")).unwrap();
        let _held = strand::state::try_lock(&world.dir.join("c/concierge.lock"))
            .unwrap()
            .expect("the lock is free");

        let (code, _, err) = world.call(&["run", "--as", "concierge"]);

        assert!(
            code == Some(2)
                && err.contains(&format!(
                    "cannot resolve SPIRA_{}:",
                    key.to_ascii_uppercase()
                )),
            "{key}: {code:?} {err}"
        );
    }
}

#[test_id(t54oq5u)]
#[test]
fn run_is_refused_by_name_when_the_gone_grace_is_not_configured() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let (_, toml) = world
        .env
        .iter()
        .find(|(name, _)| *name == "SPIRA_TOML")
        .unwrap();
    spira_config::unset_paths_in_file(Path::new(toml), &["spira.sub_gone_grace_secs"]).unwrap();
    // Held here, so a `run` that did not refuse exits on it instead of serving for ever.
    std::fs::create_dir_all(world.dir.join("c")).unwrap();
    let _held = strand::state::try_lock(&world.dir.join("c/concierge.lock"))
        .unwrap()
        .expect("the lock is free");

    let (code, _, err) = world.call(&["run", "--as", "concierge"]);

    assert!(
        code == Some(2) && err.contains("cannot resolve SPIRA_SUB_GONE_GRACE_SECS:"),
        "{code:?} {err}"
    );
}

const READING_TOPIC: &str = "subscriber/concierge/reading";
const FIFTEEN_MINUTES_MS: u64 = 15 * 60 * 1000;

impl World {
    fn socket(&self) -> PathBuf {
        spira_sub::run::socket_path(&self.dir.join("c"), "concierge")
    }

    /// `run` on a thread of this process, timed by `clock`; returned once it reads up. It ends
    /// with the test process.
    fn run_in_process(&self, broker: &Path, clock: &VirtualClock) {
        let mut watching = Subscriber::to(broker, &["subscriber/concierge"]);
        let options = spira_sub::run::Options {
            name: "concierge".into(),
            broker: broker.to_path_buf(),
            control_dir: self.dir.join("c"),
            clock: Arc::new(clock.clone()),
            metrics: None,
            seen: spira_sub::run::Seen {
                mail_root: self.dir.join("mail"),
                mailboxes: Vec::new(),
            },
            gone_grace: Duration::ZERO,
        };
        std::thread::spawn(move || spira_sub::run::run(options));
        until(&mut watching, "up");
    }

    /// What `run` answers a `reading` request.
    fn asked_reading(&self) -> Value {
        match spira_sub::client::call(&self.socket(), &Request::Reading).unwrap() {
            Reply::Done { out, .. } => serde_json::from_str(&out).unwrap(),
            other => panic!("reading was not answered: {other:?}"),
        }
    }
}

/// The first value on the reading topic that says `state` with `unacked` lines pending.
fn reading_of(watching: &mut Subscriber, state: &str, unacked: u64) -> Value {
    loop {
        let value: Value = serde_json::from_slice(&watching.recv().payload).unwrap();
        if value["state"] == state && value["unacked"] == unacked {
            return value;
        }
    }
}

#[test_id(t2ys36u)]
#[test]
fn a_delivery_left_unacked_for_fifteen_minutes_reads_unconfirmed_until_its_row_and_a_killed_channel_reads_gone(
) {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    world.record_session("sess-a");
    world.append("sess-a", "{\"type\":\"assistant\"}");
    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );
    let clock = VirtualClock::new(1_000_000);
    let mut watching = Subscriber::to(broker.socket(), &[READING_TOPIC]);
    world.run_in_process(broker.socket(), &clock);
    assert_eq!(
        reading_of(&mut watching, "gone", 0),
        json!({"state": "gone", "since_ms": 1_000_000, "last_ack_ms": null, "unacked": 0})
    );

    clock.advance(1_000);
    let (channel, greeting) = world.concierge();
    assert_eq!(
        reading_of(&mut watching, "reading", 1),
        json!({"state": "reading", "since_ms": 1_001_000, "last_ack_ms": null, "unacked": 1})
    );
    world.append("sess-a", &channel_row(&greeting, "sess-a"));
    assert_eq!(
        reading_of(&mut watching, "reading", 0)["last_ack_ms"],
        1_001_000
    );

    clock.advance(1_000);
    // Not `ok`: this `run` has no store, so it warns that it cannot check the filter.
    let (code, _, err) = world.call(&["add", "release/active", "--once"]);
    assert_eq!(code, Some(0), "{err}");
    let pushed = channel.delivery();
    reading_of(&mut watching, "reading", 1);
    clock.advance(FIFTEEN_MINUTES_MS - 1);
    assert_eq!(
        world.asked_reading()["state"],
        "reading",
        "a millisecond short of the deadline"
    );
    assert!(
        world.screen().contains("\nreading: reading\n"),
        "{}",
        world.screen()
    );

    clock.advance(1);
    let answered = world.asked_reading();
    let published = reading_of(&mut watching, "unconfirmed", 1);

    assert_eq!(
        published,
        json!({"state": "unconfirmed", "since_ms": 1_002_000 + FIFTEEN_MINUTES_MS, "last_ack_ms": 1_001_000, "unacked": 1})
    );
    assert_eq!(answered, published);
    assert!(
        world.screen().contains("\nreading: unconfirmed\n"),
        "{}",
        world.screen()
    );

    clock.advance(5_000);
    world.append("sess-a", &channel_row(&pushed.seq, "sess-a"));
    let back = reading_of(&mut watching, "reading", 0);
    assert_eq!(
        back,
        json!({"state": "reading", "since_ms": 1_007_000 + FIFTEEN_MINUTES_MS, "last_ack_ms": 1_007_000 + FIFTEEN_MINUTES_MS, "unacked": 0})
    );

    clock.advance(1_000);
    drop(channel);
    let gone = reading_of(&mut watching, "gone", 0);
    assert_eq!(gone["since_ms"], 1_008_000 + FIFTEEN_MINUTES_MS);
    assert_eq!(world.asked_reading(), gone);
}

#[test_id(tgvsgkc)]
#[test]
fn a_subscription_that_covers_the_reading_topic_is_not_handed_its_own_verdict() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    record(
        world.dir.path(),
        &[("subscriber/concierge/reading", ""), ("release/active", "")],
    );
    let _run = world.run(broker.socket());
    world.ok(&["add", "subscriber/+/reading"]);
    world.ok(&["add", "release/active"]);
    let receiving = world.receive();

    publish(
        &publisher("t", broker.socket()),
        "release/active",
        json!({"release": "r1"}),
    );

    // Had the verdict been delivered, it would be ahead of this: it was published on attach.
    let (_, first) = next_of(receiving);
    assert_eq!(
        first.expect("the stream ended").text,
        "[sub:s2] release/active release=r1"
    );
}

const AGE: &str = "session/sp-a/age/30m";
const BEAD: &str = "bead/sp-a/state";

/// What the publisher on the two watched topics says, now and after every reconnect.
fn watched_values(bead: Value) -> [(&'static str, Value); 2] {
    [(BEAD, bead), (AGE, json!({"at": 7, "sessions": 1}))]
}

impl World {
    /// The acking reader of `session`.
    fn receive_for(&self, session: &str) -> Receiving {
        spira_sub::client::receive_for(&self.socket(), Some(session)).unwrap()
    }

    /// Subscribes the two watched filters and a third that the marker is published on.
    fn watch_two_and_a_marker(&self) {
        for filter in ["bead/+/state", "session/+/age/+", "release/active"] {
            assert_eq!(self.call(&["add", filter]).0, Some(0));
        }
    }

    /// The acking reader of "sess-a", past a delivery of each of `topics`, all acked and saved.
    fn acked_by_sess_a(&self, p: &Publisher, values: &[(&str, Value)]) -> Receiving {
        let mut receiving = self.receive_for("sess-a");
        for (topic, value) in values {
            publish(p, topic, value.clone());
            let (mut back, next) = next_of(receiving);
            back.ack(next.expect("the stream ended").seq).unwrap();
            receiving = back;
            self.until_set(topic, "given", |set| set.contains(&format!("\"{topic}\":")));
        }
        receiving
    }

    /// Returns once `run` holds what the broker retained when it was asked: an add's
    /// acknowledgement comes behind every earlier subscribe's retained values.
    fn caught_up(&self) {
        assert_eq!(self.call(&["add", "round/#"]).0, Some(0));
    }
}

/// What `receiving` is sent ahead of a value on the third topic published only now.
fn sent_before_the_marker(
    mut receiving: Receiving,
    p: &Publisher,
    release: &str,
) -> (Receiving, Vec<String>) {
    publish(p, "release/active", json!({"release": release}));
    let mut sent = Vec::new();
    loop {
        let (back, next) = next_of(receiving);
        receiving = back;
        let mut delivery = next.expect("the stream ended");
        receiving.ack(delivery.seq).unwrap();
        if delivery.text.contains("release/active") {
            sent.sort();
            return (receiving, sent);
        }
        sent.push(std::mem::take(&mut delivery.text));
    }
}

/// `run` stopped, once the broker has said it is gone.
fn stop_run(broker: &Path, run: ChildGuard) {
    let mut watching = Subscriber::to(broker, &["subscriber/concierge"]);
    drop(run);
    until(&mut watching, "gone");
}

/// What the acking reader of `session` is sent on re-attaching to a restarted `run`, after
/// `meanwhile` was published with none up. "sess-a" had acked [`watched_values`] of `bead`.
fn replayed_after_a_run_restart(
    bead: Value,
    meanwhile: &[(&str, Value)],
    session: &str,
) -> Vec<String> {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    world.watch_two_and_a_marker();
    let p = publisher("t", broker.socket());
    let first = world.acked_by_sess_a(&p, &watched_values(bead));
    stop_run(broker.socket(), run);
    drop(first);
    for (topic, value) in meanwhile {
        publish(&p, topic, value.clone());
    }

    let _again = world.run(broker.socket());
    world.caught_up();

    sent_before_the_marker(world.receive_for(session), &p, "r1").1
}

#[test_id(trjbrev)]
#[test]
fn a_restarted_run_replays_nothing_its_session_acked() {
    assert_eq!(
        replayed_after_a_run_restart(json!({"state": "WORKING", "at": 7}), &[], "sess-a"),
        Vec::<String>::new()
    );
}

#[test_id(tv65p8a)]
#[test]
fn a_republish_that_leaves_out_an_acked_null_field_is_not_news() {
    let without = [(BEAD, json!({"state": "WORKING", "at": 7}))];
    assert_eq!(
        replayed_after_a_run_restart(
            json!({"state": "WORKING", "from": null, "at": 7}),
            &without,
            "sess-a"
        ),
        Vec::<String>::new()
    );
}

#[test_id(trqfn8v)]
#[test]
fn a_value_changed_while_run_was_down_is_delivered_once_on_re_attach() {
    let changed = [(BEAD, json!({"state": "LANDED", "at": 8}))];
    assert_eq!(
        replayed_after_a_run_restart(json!({"state": "WORKING", "at": 7}), &changed, "sess-a"),
        ["[sub:s1] bead/sp-a/state state=LANDED at=8"]
    );
}

#[test_id(ttxkgf8)]
#[test]
fn a_restarted_run_replays_another_session_every_current_value() {
    assert_eq!(
        replayed_after_a_run_restart(json!({"state": "WORKING", "at": 7}), &[], "sess-b"),
        [
            "[sub:s1] bead/sp-a/state state=WORKING at=7",
            "[sub:s2] session/sp-a/age/30m at=7 sessions=1"
        ]
    );
}

#[test_id(t8r2k75)]
#[test]
fn a_value_sent_and_never_acked_is_delivered_again_to_the_same_session() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    world.watch_two_and_a_marker();
    let p = publisher("t", broker.socket());
    let first = world.acked_by_sess_a(
        &p,
        &watched_values(json!({"state": "WORKING", "at": 7}))[..1],
    );
    publish(&p, AGE, json!({"at": 7, "sessions": 1}));
    let (first, unacked) = next_of(first);
    assert!(unacked.is_some_and(|d| d.text.contains(AGE)));
    stop_run(broker.socket(), run);
    drop(first);

    let (_again, logged) = world.run_noted(broker.socket());
    world.caught_up();

    let (_, sent) = sent_before_the_marker(world.receive_for("sess-a"), &p, "r1");
    assert_eq!(sent, ["[sub:s2] session/sp-a/age/30m at=7 sessions=1"]);
    let why = loop {
        let line = logged
            .recv_timeout(FAILSAFE)
            .expect("run never counted its replay");
        if line.contains("replayed") {
            break line;
        }
    };
    assert!(why.ends_with("replayed 1 state value(s): 1 never acked, 0 changed, 0 reader's session changed, 0 cleared"), "{why}");
}

/// A publisher that says `values` again on every connect to a broker.
fn republishing(broker: &Path, values: [(&'static str, Value); 2]) -> Publisher {
    let p = publisher("bridge", broker);
    p.on_connect(move |again| {
        for (topic, value) in &values {
            again
                .publish(spira_pub::Class::State, topic, value)
                .unwrap();
        }
    });
    up(&p);
    p
}

#[test_id(thrjbyp)]
#[test]
fn a_restarted_broker_whose_publishers_say_their_values_again_replays_nothing() {
    let mut broker = Broker::up();
    let world = World::new(broker.socket());
    let _run = world.run(broker.socket());
    world.watch_two_and_a_marker();
    let values = watched_values(json!({"state": "WORKING", "at": 7}));
    let bridge = republishing(broker.socket(), values.clone());
    let live = world.acked_by_sess_a(&bridge, &values);

    broker.restart();
    until(
        &mut Subscriber::to(broker.socket(), &["subscriber/concierge"]),
        "up",
    );
    await_retained(broker.socket(), &[BEAD, AGE]);
    world.caught_up();

    let marker = publisher("g", broker.socket());
    let (live, sent) = sent_before_the_marker(live, &marker, "r1");
    assert_eq!(sent, Vec::<String>::new());
    drop(live);
    assert_eq!(
        sent_before_the_marker(world.receive_for("sess-a"), &marker, "r2").1,
        Vec::<String>::new()
    );
}

/// Returns once the broker retains a value on each of `topics`.
fn await_retained(broker: &Path, topics: &[&str]) {
    let mut watching = Subscriber::to(broker, topics);
    let mut owed: Vec<&str> = topics.to_vec();
    while !owed.is_empty() {
        let got = watching.recv();
        owed.retain(|t| *t != got.topic);
    }
}

/// An activation restarts the broker and then `run`, so the new `run` meets a broker that has
/// held the old one's `up` and not yet every publisher's value.
#[test_id(tuck3t9)]
#[test]
fn a_run_restarted_after_the_broker_keeps_what_a_late_publisher_has_yet_to_say_again() {
    let mut broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    world.watch_two_and_a_marker();
    let values = watched_values(json!({"state": "WORKING", "at": 7}));
    let first = world.acked_by_sess_a(&publisher("t", broker.socket()), &values);
    drop(first);

    broker.restart();
    until(
        &mut Subscriber::to(broker.socket(), &["subscriber/concierge"]),
        "up",
    );
    // The old `run` has seen the new broker's whole retained burst before it goes.
    world.caught_up();
    stop_run(broker.socket(), run);
    let _again = world.run(broker.socket());
    world.caught_up();
    let reader = world.receive_for("sess-a");
    let late = publisher("late", broker.socket());
    for (topic, value) in &values {
        publish(&late, topic, value.clone());
    }

    assert_eq!(
        sent_before_the_marker(reader, &late, "r1").1,
        Vec::<String>::new()
    );
}

/// More values than the broker keeps in flight, so most of the retained burst is queued
/// behind it, and `up` behind that.
#[test_id(tub8lm9)]
#[test]
fn a_restarted_run_replays_nothing_of_a_retained_burst_longer_than_the_brokers_window() {
    let broker = Broker::up();
    let world = World::new(broker.socket());
    let run = world.run(broker.socket());
    world.watch_two_and_a_marker();
    let p = publisher("t", broker.socket());
    let mut first = world.receive_for("sess-a");
    let topics: Vec<String> = (0..300).map(|n| format!("bead/sp-{n}/state")).collect();
    for topic in &topics {
        publish(&p, topic, json!({"state": "WORKING"}));
        let (mut back, next) = next_of(first);
        back.ack(next.expect("the stream ended").seq).unwrap();
        first = back;
    }
    world.until_set("every digest", "written", |set| {
        topics.iter().all(|t| set.contains(&format!("\"{t}\":")))
    });
    stop_run(broker.socket(), run);
    drop(first);

    let _again = world.run(broker.socket());
    world.caught_up();

    assert_eq!(
        sent_before_the_marker(world.receive_for("sess-a"), &p, "r1").1,
        Vec::<String>::new()
    );
}
