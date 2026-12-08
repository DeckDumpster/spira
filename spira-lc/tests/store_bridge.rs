// covers: spira-lc/src/control/bridge.rs spira-lc/src/control/store.rs spira-lc/src/control/store/asks.rs spira-lc/src/serve.rs
//! `spira-lc serve`'s store bridge against a real broker. A running server, because what is
//! under test is the process's own publisher, its reconnect and its stderr.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

use lifecycle::bead::{BeadState, LifecycleRow};
use runtime::ports::VirtualClock;
use serde_json::{json, Value};
use state_store::{Config, Contract, Object, Ports, Request, Txn};
use state_store_sqlite::{Options, SqliteBackend};
use testkit::broker::{Broker, Subscriber};

/// Bounds each wait on the server or the broker, so a broken one fails instead of hanging.
const FAILSAFE: Duration = Duration::from_secs(30);
const PINNED_NOW: i64 = 1_800_000_000;
const TIP: &str = "0123456789abcdef0123456789abcdef01234567";
const PUBLISHER: &str = "publisher/lc-serve";

struct Server {
    child: Child,
    socket: PathBuf,
    stderr: Receiver<String>,
    dir: testkit::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Server {
    /// A server on a new store, which `seed` writes to first.
    fn start(broker: &Broker, metrics: &str, seed: impl FnOnce(&Path)) -> Server {
        let dir = testkit::TempDir::new("spira-lc-store-bridge");
        let run_dir = dir.join("run");
        std::fs::create_dir_all(&run_dir).unwrap();
        let store = dir.join("control.db");
        drop(
            SqliteBackend::open(
                &store,
                Options {
                    max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                    ..Options::default()
                },
            )
            .unwrap(),
        );
        seed(&store);
        let socket = dir.join("lc.sock");
        let (d, r, s, sock) = (
            dir.display().to_string(),
            run_dir.display().to_string(),
            store.display().to_string(),
            socket.display().to_string(),
        );
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_WORKSPACES", &d),
                ("SPIRA_RUN", &r),
                ("SPIRA_LC_STORE_PATH", &s),
                ("SPIRA_LC_SOCKET", &sock),
                ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_METRICS_ENDPOINT", metrics),
            ],
        );
        std::fs::create_dir_all(dir.join("release/bin")).unwrap();
        let home = spira_config::resolve::locate_home_for_process()
            .expect("SPIRA_HOME names the harness tree");
        let mut child = Command::new(testkit::bin_exe("spira-lc"))
            .arg("serve")
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("SPIRA_TOML", &toml)
            .env("SPIRA_HOME", &home)
            .env("SPIRA_NOW", PINNED_NOW.to_string())
            .env("SPIRA_RELEASE", dir.join("release"))
            .env("HOME", dir.join("home"))
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc serve runs");
        let lines = BufReader::new(child.stderr.take().unwrap()).lines();
        let (tx, stderr) = channel();
        std::thread::spawn(move || lines.map_while(Result::ok).for_each(|l| drop(tx.send(l))));
        let server = Server {
            child,
            socket,
            stderr,
            dir,
        };
        server.wait_line(" ready after ");
        server
    }

    fn wait_line(&self, needle: &str) -> String {
        let mut said = Vec::new();
        loop {
            match self.stderr.recv_timeout(FAILSAFE) {
                Ok(line) if line.contains(needle) => return line,
                Ok(line) => said.push(line),
                Err(e) => panic!(
                    "the server never said {needle:?} ({e}): {}",
                    said.join("\n")
                ),
            }
        }
    }

    fn call(&self, words: &[&str]) -> (i32, String) {
        let argv: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        let reply = spira_store::lc_call::exchange_once(
            spira_store::lc_call::connect(&self.socket).unwrap(),
            &argv,
            None,
        )
        .expect("serve answers");
        (reply.code, reply.text())
    }

    fn create(&self, id: &str) {
        let (code, out) = self.call(&["create-bead", id, "--ready"]);
        assert_eq!(code, 0, "{out}");
    }

    fn event(
        &self,
        id: &str,
        expect: &str,
        version: u64,
        actor: &str,
        kind: Value,
    ) -> (i32, String) {
        let (version, kind) = (version.to_string(), kind.to_string());
        self.call(&[
            "event",
            "bead",
            id,
            "--expect",
            expect,
            "--version",
            &version,
            "--actor",
            actor,
            "--kind",
            &kind,
        ])
    }

    /// A builder's claim of a READY bead born at version 0.
    fn claim(&self, id: &str) {
        let kind = json!({"Claim": {"holder": "dwarf-1", "lease_until": PINNED_NOW + 3_600, "persona": "builder"}});
        let (code, out) = self.event(id, "READY", 0, "dwarf-1", kind);
        assert_eq!(code, 0, "{out}");
    }
}

/// A DROPPED record, written straight to the store: the verb that drops a bead reads the
/// content store, which this fixture has none of.
fn seed_dropped(store: &Path, id: &str) {
    let backend = SqliteBackend::open(
        store,
        Options {
            max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
            ..Options::default()
        },
    )
    .unwrap();
    let ports = Ports::virtual_clock(&VirtualClock::new(0));
    let contract = Contract::open(
        backend,
        ports,
        Config {
            min_lock_ttl_ms: 1_000,
        },
    )
    .unwrap();
    let mut row = LifecycleRow::filed(id);
    row.state = BeadState::Dropped;
    let mut record = serde_json::to_value(row).unwrap();
    record["updated_at"] = json!(PINNED_NOW);
    let put = Txn::new().put(&format!("lifecycle/{id}"), Object::new(record));
    assert!(
        contract
            .txn(&put, &Request::new("seed", "test", "seed"))
            .unwrap()
            .succeeded
    );
}

fn next(sub: &mut Subscriber) -> (String, Value) {
    let d = sub.recv();
    (d.topic, serde_json::from_slice(&d.payload).unwrap())
}

/// The latest value of each topic, read until every one of `wanted` has arrived.
fn until(sub: &mut Subscriber, wanted: &[&str]) -> BTreeMap<String, Value> {
    let mut got = BTreeMap::new();
    while !wanted.iter().all(|w| got.contains_key(*w)) {
        let (topic, value) = next(sub);
        got.insert(topic, value);
    }
    got
}

/// A server whose bridge the broker has seen come up.
fn bridged(broker: &Broker) -> Server {
    watched(Server::start(broker, "", |_| {}), broker)
}

fn watched(server: Server, broker: &Broker) -> Server {
    wait_up(broker);
    server
}

fn wait_up(broker: &Broker) {
    let mut watch = Subscriber::to(broker.socket(), &[PUBLISHER]);
    while next(&mut watch).1["state"] != "up" {}
}

#[test_id(tbdarbf)]
#[test]
fn a_claim_is_published_as_the_beads_state_and_its_session_count() {
    let broker = Broker::up();
    let server = bridged(&broker);
    let mut watching = Subscriber::to(broker.socket(), &["bead/+/state", "bead/+/sessions"]);
    server.create("sp-bra");
    server.claim("sp-bra");

    let got = until(
        &mut watching,
        &["bead/sp-bra/state", "bead/sp-bra/sessions"],
    );
    assert_eq!(
        got["bead/sp-bra/state"],
        json!({"state": "WORKING", "from": "READY", "actor": "dwarf-1", "at": PINNED_NOW})
    );
    assert_eq!(
        got["bead/sp-bra/sessions"],
        json!({"sessions": 1, "holder": "dwarf-1", "at": PINNED_NOW})
    );

    let mut late = Subscriber::to(broker.socket(), &["bead/sp-bra/state"]);
    assert_eq!(
        next(&mut late).1["state"],
        "WORKING",
        "the state is retained for a later subscriber"
    );
}

#[test_id(tnchd8g)]
#[test]
fn a_refused_transition_publishes_nothing() {
    let broker = Broker::up();
    let server = bridged(&broker);
    server.create("sp-bra");
    server.create("sp-brb");
    let mut watching = Subscriber::to(broker.socket(), &["bead/+/state", "bead/+/sessions"]);
    let (code, out) = server.event("sp-bra", "READY", 0, "reaper", json!("HolderDead"));
    assert_eq!(code, 3, "the event is refused: {out}");
    server.claim("sp-brb");

    // One thread publishes in commit order, so anything of the refusal would come first.
    assert_eq!(next(&mut watching).0, "bead/sp-brb/state");
    assert_eq!(next(&mut watching).0, "bead/sp-brb/sessions");
}

#[test_id(t3o6rgu)]
#[test]
fn a_restarted_broker_is_handed_every_open_beads_state_again_and_no_terminal_one() {
    let mut broker = Broker::up();
    let sink = testkit::otlp::Sink::start();
    let server = watched(
        Server::start(&broker, &sink.addr, |store| {
            seed_dropped(store, "sp-brgone")
        }),
        &broker,
    );
    let mut before = Subscriber::to(broker.socket(), &["bead/+/state", "bead/+/sessions"]);
    server.create("sp-bropen");
    server.claim("sp-bropen");
    let (code, out) = server.event(
        "sp-bropen",
        "WORKING",
        1,
        "dwarf-1",
        json!({"Submit": {"tip": TIP}}),
    );
    assert_eq!(code, 0, "{out}");
    let mut held = until(
        &mut before,
        &["bead/sp-bropen/state", "bead/sp-bropen/sessions"],
    );
    while held["bead/sp-bropen/state"]["state"] != "SUBMITTED" {
        let (topic, value) = next(&mut before);
        held.insert(topic, value);
    }
    let (code, out) = server.call(&["show", "sp-brgone"]);
    assert!(
        code == 0 && out.contains("DROPPED"),
        "the terminal record is there to be left out: {code} {out}"
    );

    broker.restart();
    let mut after = Subscriber::to(broker.socket(), &["bead/+/state", "bead/+/sessions"]);
    let mut again = until(
        &mut after,
        &["bead/sp-bropen/state", "bead/sp-bropen/sessions"],
    );
    // A later transition is published behind the whole republish, so it marks its end.
    server.create("sp-brlast");
    server.claim("sp-brlast");
    again.extend(until(&mut after, &["bead/sp-brlast/state"]));

    assert_eq!(again["bead/sp-bropen/state"], held["bead/sp-bropen/state"]);
    assert_eq!(
        again["bead/sp-bropen/sessions"],
        held["bead/sp-bropen/sessions"]
    );
    assert!(
        !again.contains_key("bead/sp-brgone/state"),
        "a terminal bead was republished: {again:?}"
    );

    let mut late = Subscriber::to(broker.socket(), &["bead/sp-bropen/state"]);
    assert_eq!(next(&mut late).1, held["bead/sp-bropen/state"]);
    sink.expect(
        &["spira_lc_republished", "spira_lc_republish_seconds"],
        FAILSAFE,
    );
}

#[test_id(t6vqm9u)]
#[test]
fn a_transition_with_the_broker_down_is_applied_and_the_failed_publish_is_logged() {
    let mut broker = Broker::up();
    let server = bridged(&broker);
    server.create("sp-bra");
    broker.stop();
    server.wait_line("spira-pub[lc-serve]: lost the broker");

    server.claim("sp-bra");

    let line = server.wait_line("publish failed (bead/sp-bra/state)");
    assert!(line.contains("spira-pub[lc-serve]"), "{line}");
    let (code, out) = server.call(&["show", "sp-bra"]);
    assert!(code == 0 && out.contains("WORKING"), "{code} {out}");
}

#[test_id(tc47ons)]
#[test]
fn an_unfiled_incident_is_a_retained_topic_until_it_is_filed_and_survives_a_broker_restart() {
    let mut broker = Broker::up();
    let server = bridged(&broker);
    let mut watching = Subscriber::to(broker.socket(), &["incident/#"]);
    let incidents = |words: &[&str]| {
        let argv: Vec<&str> = std::iter::once("incidents")
            .chain(words.iter().copied())
            .collect();
        let (code, out) = server.call(&argv);
        assert_eq!(code, 0, "{words:?}: {out}");
    };
    let raise = |reference: &str| {
        incidents(&[
            "raise",
            &json!({ "reference": reference, "title": "t", "repo": "spira" }).to_string(),
        ])
    };

    raise("incident:bridge/a");
    let (topic, value) = next(&mut watching);
    assert_eq!(topic, "incident/incident:bridge-a");
    assert_eq!(
        value,
        json!({"reference": "incident:bridge/a", "title": "t", "repo": "spira", "state": "pending", "reason": null, "events": 1, "first_at": PINNED_NOW, "last_at": PINNED_NOW, "bead": null})
    );
    incidents(&[
        "record",
        "incident:bridge%2Fa",
        "refused",
        "--reason",
        "walled",
    ]);
    let (_, refused) = next(&mut watching);
    assert_eq!(
        (refused["state"].clone(), refused["reason"].clone()),
        (json!("refused"), json!("walled"))
    );
    let mut late = Subscriber::to(broker.socket(), &[topic.as_str()]);
    assert_eq!(
        next(&mut late).1,
        refused,
        "retained for a later subscriber"
    );

    incidents(&["retry", "incident:bridge%2Fa"]);
    assert_eq!(next(&mut watching).1["state"], "pending");
    incidents(&["claim", "incident:bridge%2Fa", "--by", "t", "--for", "600"]);
    assert_eq!(next(&mut watching).1["state"], "filing");
    incidents(&["record", "incident:bridge%2Fa", "filed", "sp-bra"]);
    let cleared = watching.recv();
    assert_eq!(
        (cleared.topic.as_str(), cleared.payload.len()),
        (topic.as_str(), 0)
    );

    raise("incident:one");
    raise("incident:two");
    raise("incident:three");
    incidents(&["claim", "incident:three", "--by", "t", "--for", "600"]);
    incidents(&["record", "incident:three", "filed", "sp-brb"]);
    while !watching.recv().payload.is_empty() {}
    broker.restart();
    wait_up(&broker);
    let mut after = Subscriber::to(broker.socket(), &["incident/+"]);
    // A later raise is published behind the whole republish, so it marks its end.
    raise("incident:last");
    let mut again = BTreeMap::new();
    while !again.contains_key("incident/incident:last") {
        let d = after.recv();
        if !d.payload.is_empty() {
            again.insert(
                d.topic,
                serde_json::from_slice::<Value>(&d.payload).unwrap(),
            );
        }
    }
    assert_eq!(
        again.keys().collect::<Vec<_>>(),
        [
            "incident/incident:last",
            "incident/incident:one",
            "incident/incident:two"
        ]
    );
}

fn ask_words<'a>(id: &'a str, exit: &'a str) -> Vec<&'a str> {
    let mut words = vec![
        "close-ask",
        id,
        "--exit",
        exit,
        "--quote",
        "q",
        "--actor",
        "operator",
    ];
    if exit == "answered" {
        words.extend(["--channel", "pane"]);
    }
    words
}

fn open_ask(work_bead: Value, subject: Value) -> Value {
    json!({"state": "OPEN", "subject": subject, "class": null, "work_bead": work_bead, "default": null, "at": PINNED_NOW})
}

fn closed_ask(exit: &str) -> Value {
    let (state, channel) = match exit {
        "answered" => ("ANSWERED", json!("pane")),
        "default" => ("DEFAULT_TAKEN", Value::Null),
        _ => ("WITHDRAWN", Value::Null),
    };
    json!({"state": state, "work_bead": "sp-w", "closed_by": "operator", "quote": "q", "channel": channel, "at": PINNED_NOW})
}

fn ask_is_retained_until_closed_by(exit: &str) {
    let broker = Broker::up();
    let server = bridged(&broker);
    let mut watching = Subscriber::to(broker.socket(), &["ask/#"]);
    let (code, out) = server.call(&[
        "create-ask",
        "sp-a",
        "--work-bead",
        "sp-w",
        "--subject",
        "Which way?",
    ]);
    assert_eq!(code, 0, "{out}");

    let open = open_ask(json!("sp-w"), json!("Which way?"));
    assert_eq!(next(&mut watching), ("ask/sp-a".into(), open.clone()));
    let mut late = Subscriber::to(broker.socket(), &["ask/sp-a"]);
    assert_eq!(next(&mut late).1, open, "retained for a later subscriber");

    let (code, out) = server.call(&ask_words("sp-a", exit));
    assert_eq!(code, 0, "{out}");
    let closed = watching.recv();
    assert_eq!(closed.topic, "ask/sp-a");
    assert_eq!(
        serde_json::from_slice::<Value>(&closed.payload).ok(),
        Some(closed_ask(exit)),
        "the close is said before the clear"
    );
    let cleared = watching.recv();
    assert_eq!(
        (cleared.topic.as_str(), cleared.payload.len()),
        ("ask/sp-a", 0)
    );

    assert_eq!(broker.retained("ask/#"), []);
}

#[test_id(t9uj1zf)]
#[test]
fn an_answered_ask_is_no_longer_a_retained_topic() {
    ask_is_retained_until_closed_by("answered");
}

#[test_id(tzur80c)]
#[test]
fn an_ask_closed_by_its_default_is_no_longer_a_retained_topic() {
    ask_is_retained_until_closed_by("default");
}

#[test_id(t4ni4n0)]
#[test]
fn a_withdrawn_ask_is_no_longer_a_retained_topic() {
    ask_is_retained_until_closed_by("withdrawn");
}

#[test_id(t4xjxbu)]
#[test]
fn a_restarted_broker_is_handed_every_open_ask_again_and_no_closed_one() {
    let mut broker = Broker::up();
    let server = bridged(&broker);
    for id in ["sp-aone", "sp-atwo", "sp-agone"] {
        let (code, out) = server.call(&["create-ask", id, "--subject", id]);
        assert_eq!(code, 0, "{out}");
    }
    let (code, out) = server.call(&ask_words("sp-agone", "withdrawn"));
    assert_eq!(code, 0, "{out}");
    // The clear is the last thing published before the restart.
    let mut before = Subscriber::to(broker.socket(), &["ask/#", "bead/sp-amark/state"]);
    server.create("sp-amark");
    server.claim("sp-amark");
    while before.recv().topic != "bead/sp-amark/state" {}

    broker.restart();
    wait_up(&broker);
    let mut after = Subscriber::to(broker.socket(), &["ask/#"]);
    // A later ask is published behind the whole republish, so it marks its end.
    let (code, out) = server.call(&["create-ask", "sp-alast"]);
    assert_eq!(code, 0, "{out}");
    let mut again = BTreeMap::new();
    while !again.contains_key("ask/sp-alast") {
        let d = after.recv();
        if !d.payload.is_empty() {
            again.insert(
                d.topic,
                serde_json::from_slice::<Value>(&d.payload).unwrap(),
            );
        }
    }
    assert_eq!(
        again.keys().collect::<Vec<_>>(),
        ["ask/sp-alast", "ask/sp-aone", "ask/sp-atwo"]
    );
    assert_eq!(
        again["ask/sp-aone"],
        open_ask(Value::Null, json!("sp-aone"))
    );
}

#[test_id(tmi8gx3)]
#[test]
fn a_refused_close_ask_publishes_nothing() {
    let broker = Broker::up();
    let server = bridged(&broker);
    let mut watching = Subscriber::to(broker.socket(), &["ask/#"]);
    let (code, out) = server.call(&["create-ask", "sp-a"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(next(&mut watching).0, "ask/sp-a");

    let (code, out) = server.call(&ask_words("sp-wrong", "answered"));
    assert_eq!(code, 1, "the close is refused: {out}");

    // One thread publishes in commit order, so anything of the refusal would come first.
    let (code, out) = server.call(&["create-ask", "sp-b"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(next(&mut watching).0, "ask/sp-b");
}

#[test_id(t01fyto)]
#[test]
fn republish_state_puts_a_records_message_back_over_a_stale_retained_value_without_writing_the_store(
) {
    let broker = Broker::up();
    let server = watched(
        Server::start(&broker, "", |store| seed_dropped(store, "sp-brgone")),
        &broker,
    );
    let mut watching = Subscriber::to(broker.socket(), &["bead/sp-bra/state"]);
    server.create("sp-bra");
    server.claim("sp-bra");
    let claimed = until_state(&mut watching, "WORKING");
    let head = server.call(&["event-seq", "--head"]);
    let stale = json!({"state": "READY", "from": null, "actor": null, "at": 1}).to_string();
    testkit::broker::retain(
        broker.socket(),
        &[
            ("bead/sp-bra/state".into(), stale.clone()),
            ("bead/sp-brgone/state".into(), stale),
        ],
    );

    for id in ["sp-bra", "sp-brgone"] {
        let (code, out) = server.call(&["republish-state", id]);
        assert_eq!(code, 0, "{out}");
    }

    let mut after = Subscriber::to(broker.socket(), &["bead/sp-brgone/state"]);
    while next(&mut after).1["state"] != "DROPPED" {}
    let held: BTreeMap<String, String> = broker.retained("bead/sp-bra/state").into_iter().collect();
    assert_eq!(
        serde_json::from_str::<Value>(&held["bead/sp-bra/state"]).unwrap(),
        claimed,
        "the transition's own message, who moved it included"
    );
    assert_eq!(
        server.call(&["event-seq", "--head"]),
        head,
        "the store is the record and is not written"
    );
    let (code, out) = server.call(&["republish-state", "sp-nosuch"]);
    assert_eq!(code, 2, "{out}");
}

fn until_state(sub: &mut Subscriber, state: &str) -> Value {
    loop {
        let (_, value) = next(sub);
        if value["state"] == state {
            return value;
        }
    }
}

const SERVING: &str = "serve/spira-lc";

#[test_id(ty62ljq)]
#[test]
fn serve_publishes_serve_spira_lc_retained_with_its_release_once_its_socket_answers() {
    let broker = Broker::up();
    let server = Server::start(&broker, "", |_| {});
    let release = server.dir.join("release").display().to_string();
    let mut first = Subscriber::to(broker.socket(), &[SERVING]);
    assert_eq!(
        next(&mut first).1,
        json!({"release": release, "at": PINNED_NOW})
    );
    server.create("sp-brs");
    let held = Subscriber::to_v5(broker.socket(), &[SERVING]).recv();
    assert!(held.retain, "a later subscriber is handed it: {held:?}");
    let resident = (spira_pub::RESIDENT_PROPERTY.into(), "true".into());
    assert!(held.user_properties.contains(&resident), "{held:?}");
}

#[test_id(tup618l)]
#[test]
fn a_server_started_with_no_broker_serves_and_publishes_serve_spira_lc_when_one_returns() {
    let mut broker = Broker::up();
    broker.stop();
    let server = Server::start(&broker, "", |_| {});
    server.create("sp-brd");
    broker.restart();
    let (topic, value) = next(&mut Subscriber::to(broker.socket(), &[SERVING]));
    assert_eq!(
        (topic.as_str(), &value["at"]),
        (SERVING, &json!(PINNED_NOW))
    );
}
