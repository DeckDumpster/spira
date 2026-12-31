// covers: incident/src/alarm.rs incident/src/grafana.rs
//! An incident alarm's standing condition as one retained value on `alarm/<reference>`, against a
//! real broker.
#[macro_use]
extern crate spira_test_id;

use incident::alarm::{clear, Retain};
use incident::intake::now_epoch;
use runtime::ports::{os_seed, SeededRng, WallClock};
use serde_json::Value;
use spira_pub::report::retain_within;
use spira_pub::{topics, Ended};
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;
use testkit::broker::Broker;
use testkit::ClearedEnv as _;

const REFERENCE: &str = "incident:dropped/client";
const TOPIC: &str = "alarm/incident:dropped-client";

/// `incident`'s write with deadlines load cannot reach; a stopped broker is still refused at
/// once.
struct Patient(PathBuf);

impl Retain for Patient {
    fn retain(&self, topic: &str, value: Option<&Value>) -> Result<(), String> {
        // clock-safe: only ends a hung broker; every outcome is the broker's answer.
        let patience = Duration::from_secs(3600);
        let rng = Box::new(SeededRng::new(os_seed()?));
        let mut options = spira_pub::Options::new(&self.0, Arc::new(WallClock), rng);
        options.connect_deadline = patience;
        let publisher =
            spira_pub::Publisher::with("incident", options).map_err(|e| e.to_string())?;
        publisher.ended_values(Ended::Clears, &[topics::ALARMS]);
        retain_within(&publisher, topic, value, patience).map_err(|e| e.to_string())
    }
}

fn on(broker: &Broker) -> Patient {
    Patient(broker.socket().to_path_buf())
}

fn alarms(broker: &Broker) -> Vec<(String, Value)> {
    broker
        .retained("alarm/#")
        .into_iter()
        .map(|(t, v)| (t, serde_json::from_str(&v).unwrap()))
        .collect()
}

/// A condition held before alarms moved to Grafana: its retained value and its state row.
fn hold(writer: &Patient, state: &std::path::Path, reference: &str) {
    let at = now_epoch();
    let value = serde_json::json!({ "text": "made up", "since": at, "at": at });
    writer
        .retain(&incident::alarm::topic(reference), Some(&value))
        .unwrap();
    let mut rows = std::fs::read_to_string(state).unwrap_or_default();
    rows.push_str(&format!("{reference}\t{at}\t{at}\tmade up\t0\t{at}\t0\t\n"));
    std::fs::write(state, rows).unwrap();
}

#[test_id(tsvw9na)]
#[test]
fn a_clear_removes_the_retained_value_and_the_state_entry() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-topic"));
    let writer = on(&broker);
    let state = d.join("incident-alarms.tsv");
    hold(&writer, &state, REFERENCE);
    hold(&writer, &state, "incident:other");
    let held = alarms(&broker);
    assert_eq!(held.len(), 2, "{held:?}");
    assert!(held.iter().any(|(t, _)| t == TOPIC), "{held:?}");

    assert_eq!(clear(&writer, &state, REFERENCE), Ok(()));

    let left = alarms(&broker);
    assert_eq!(
        left.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>(),
        ["alarm/incident:other"]
    );
    let kept = std::fs::read_to_string(&state).unwrap();
    assert!(
        kept.starts_with("incident:other\t") && !kept.contains(REFERENCE),
        "{kept}"
    );
}

#[test_id(t6gbidb)]
#[test]
fn a_clear_the_broker_never_took_keeps_the_entry_for_another_try() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-clear"));
    let writer = on(&broker);
    let state = d.join("incident-alarms.tsv");
    hold(&writer, &state, REFERENCE);
    broker.stop();

    assert!(clear(&writer, &state, REFERENCE).is_err());

    assert!(std::fs::read_to_string(&state)
        .unwrap()
        .starts_with("incident:dropped/client\t"));
}

#[test_id(tkhjnms)]
#[test]
fn the_command_line_clears_the_alarm_a_detector_names_and_takes_no_new_one() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-cli"));
    let state = d.join("incident-alarms.tsv");
    let env = spira_config::process::fixture_metrics_env(
        &d,
        "",
        &[
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
            ("SPIRA_RUN", d.path().to_str().unwrap()),
            ("SPIRA_PUB_CONNECT_DEADLINE_MS", "60000"),
        ],
    );
    std::fs::create_dir_all(d.join("release/bin")).unwrap();
    testkit::pinned_tools_in(d.path());
    let run = |args: &[&str]| {
        std::process::Command::new(testkit::bin_exe("incident"))
            .args(args)
            .env_cleared()
            .envs(env.clone())
            .env("SPIRA_RELEASE", d.join("release"))
            .env("HOME", d.path())
            .env("SPIRA_INCIDENT_REF", REFERENCE)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    };
    hold(&on(&broker), &state, REFERENCE);

    let raised = run(&["alarm", "DOLT DROP", "-"]);
    assert_eq!(raised.status.code(), Some(2), "{raised:?}");
    let usage = run(&["alarm", "--clear"]);
    assert_eq!(usage.status.code(), Some(2));
    assert_eq!(alarms(&broker).len(), 1);

    let cleared = run(&["alarm", "--clear", REFERENCE]);

    assert!(
        cleared.status.success(),
        "{}",
        String::from_utf8_lossy(&cleared.stderr)
    );
    assert_eq!(alarms(&broker), vec![]);
    assert_eq!(std::fs::read_to_string(&state).unwrap(), "");
}

/// `incident grafana-alarms` on a loopback port over `broker`, with its state under `dir`.
struct GrafanaReceiver {
    child: testkit::ChildGuard,
    addr: String,
}

const TOKEN: &str = "fixture-token";

impl GrafanaReceiver {
    fn start(broker: &Broker, dir: &testkit::TempDir) -> GrafanaReceiver {
        Self::start_beside(broker, dir, "")
    }

    /// As [`start`], reading rule state from the Grafana at `grafana`.
    fn start_beside(broker: &Broker, dir: &testkit::TempDir, grafana: &str) -> GrafanaReceiver {
        std::fs::write(dir.join("grafana.credential"), "admin-secret").unwrap();
        std::fs::create_dir_all(dir.join("release/bin")).unwrap();
        std::fs::write(dir.join("grafana-alarm.credential"), TOKEN).unwrap();
        let env = spira_config::process::fixture_metrics_env(
            dir,
            "",
            &[
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_RUN", dir.path().to_str().unwrap()),
                ("SPIRA_METRICS_DATA", dir.path().to_str().unwrap()),
                ("SPIRA_METRICS_ALARM_ADDR", "127.0.0.1:0"),
                ("SPIRA_METRICS_GRAFANA_ADDR", grafana),
                ("SPIRA_PUB_CONNECT_DEADLINE_MS", "60000"),
            ],
        );
        testkit::pinned_tools_in(dir.path());
        let mut command = std::process::Command::new(testkit::bin_exe("incident"));
        command
            .arg("grafana-alarms")
            .env_cleared()
            .envs(env)
            .env("SPIRA_RELEASE", dir.join("release"))
            .env("HOME", dir.path())
            .stdout(Stdio::piped());
        let mut child = testkit::ChildGuard::spawn(&mut command);
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.pipes().0.unwrap()),
            &mut line,
        )
        .unwrap();
        let addr = line
            .trim()
            .strip_prefix("grafana-alarms: listening on ")
            .unwrap_or_else(|| panic!("not listening: {line:?}"))
            .to_string();
        GrafanaReceiver { child, addr }
    }

    /// The status of one webhook POST carrying `alerts`.
    fn post(&self, token: &str, alerts: &[Value]) -> u16 {
        use std::io::{Read as _, Write as _};
        let body = serde_json::json!({ "status": "firing", "alerts": alerts }).to_string();
        let mut stream = std::net::TcpStream::connect(&self.addr).unwrap();
        write!(
            stream,
            "POST /grafana HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply.split(' ').nth(1).unwrap().parse().unwrap()
    }
}

/// One alert of a webhook body, as Grafana 11 writes it.
fn alert(status: &str, unit: &str, reading: u32) -> Value {
    serde_json::json!({
        "status": status,
        "labels": {"alertname": "Restart over bound", "spira_rule": "spira-restart", "unit": unit},
        "annotations": {"summary": format!("{unit} took {reading}s")},
        "startsAt": "2026-01-02T03:04:05.5Z",
        "endsAt": "0001-01-01T00:00:00Z",
        "fingerprint": format!("fp-{unit}"),
    })
}

fn grafana_topics(broker: &Broker) -> Vec<(String, Value)> {
    alarms(broker)
        .into_iter()
        .filter(|(t, _)| t.starts_with("alarm/grafana/"))
        .collect()
}

#[test_id(tr3k73c)]
#[test]
fn a_firing_grafana_rule_is_one_retained_value_until_it_resolves() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm"));
    let receiver = GrafanaReceiver::start(&broker, &d);

    assert_eq!(receiver.post(TOKEN, &[alert("firing", "a", 90)]), 200);

    let first = grafana_topics(&broker);
    let [(topic, value)] = first.as_slice() else {
        panic!("one firing rule: {first:?}")
    };
    assert_eq!(topic, "alarm/grafana/spira-restart");
    assert_eq!(value["title"], "Restart over bound", "{value}");
    assert_eq!(value["summary"], "a took 90s", "{value}");
    assert_eq!(value["state"], "firing", "{value}");
    assert_eq!(value["text"], "Restart over bound: a took 90s", "{value}");
    assert_eq!(value["since"], 1_767_323_045_i64, "{value}");
    assert!(value["at"].as_i64().is_some_and(|at| at > 0), "{value}");

    assert_eq!(receiver.post(TOKEN, &[alert("firing", "a", 95)]), 200);
    assert_eq!(
        grafana_topics(&broker),
        first,
        "a repeat changes nothing a subscriber sees"
    );

    assert_eq!(receiver.post(TOKEN, &[alert("resolved", "a", 95)]), 200);
    assert_eq!(grafana_topics(&broker), vec![]);
}

#[test_id(trcow0c)]
#[test]
fn a_firing_grafana_rule_carries_the_runbook_its_annotation_names() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-runbook"));
    let receiver = GrafanaReceiver::start(&broker, &d);
    let mut firing = alert("firing", "a", 90);
    firing["annotations"]["runbook"] = serde_json::json!("alarm-restart-over-bound");

    assert_eq!(receiver.post(TOKEN, &[firing]), 200);

    let held = grafana_topics(&broker);
    let [(_, value)] = held.as_slice() else {
        panic!("one firing rule: {held:?}")
    };
    assert_eq!(value["runbook"], "alarm-restart-over-bound", "{value}");
}

/// The provisioned rule `uid`, as Grafana reads it.
fn provisioned_rule(uid: &str) -> serde_yaml::Value {
    let dir = testkit::manifest_dir().join("../spira/metrics/grafana/provisioning/alerting");
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|e| {
            let doc: serde_yaml::Value =
                serde_yaml::from_str(&std::fs::read_to_string(e.unwrap().path()).unwrap()).unwrap();
            doc["groups"].as_sequence().cloned().unwrap_or_default()
        })
        .flat_map(|g| g["rules"].as_sequence().cloned().unwrap_or_default())
        .find(|r| r["uid"].as_str() == Some(uid))
        .unwrap_or_else(|| panic!("no rule {uid}"))
}

#[test_id(tiglyt5)]
#[test]
fn the_metrics_store_rule_is_held_with_its_title_summary_and_runbook_until_it_resolves() {
    const UID: &str = "spira-metrics-store-unreachable";
    let rule = provisioned_rule(UID);
    let said = |v: &serde_yaml::Value| v.as_str().unwrap().to_string();
    let title = said(&rule["title"]);
    let (summary, runbook) = (
        said(&rule["annotations"]["summary"]),
        said(&rule["annotations"]["runbook"]),
    );
    assert_eq!(title, "The metrics store is unreachable");
    assert_eq!(runbook, "alarm-metrics-store-unreachable");
    // What Grafana posts for an evaluation error read as firing: the rule's own name and
    // annotations, beside the reason.
    let notified = |status: &str| {
        serde_json::json!({
            "status": status,
            "labels": {"alertname": title, "spira_rule": UID},
            "annotations": {"summary": summary, "runbook": runbook, "Error": "connection refused"},
            "startsAt": "2026-01-02T03:04:05Z",
            "endsAt": "0001-01-01T00:00:00Z",
            "fingerprint": "fp-store",
        })
    };
    let (broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-store"));
    let receiver = GrafanaReceiver::start(&broker, &d);

    assert_eq!(receiver.post(TOKEN, &[notified("firing")]), 200);

    let held = grafana_topics(&broker);
    let [(topic, value)] = held.as_slice() else {
        panic!("one alarm: {held:?}")
    };
    assert_eq!(topic, "alarm/grafana/spira-metrics-store-unreachable");
    assert_eq!(value["title"], title.as_str(), "{value}");
    assert_eq!(value["summary"], summary.as_str(), "{value}");
    assert_eq!(value["runbook"], runbook.as_str(), "{value}");

    assert_eq!(receiver.post(TOKEN, &[notified("resolved")]), 200);
    assert_eq!(grafana_topics(&broker), vec![]);
}

#[test_id(tzwbadz)]
#[test]
fn a_rule_firing_for_two_label_sets_is_cleared_when_both_have_resolved() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-sets"));
    let receiver = GrafanaReceiver::start(&broker, &d);
    assert_eq!(receiver.post(TOKEN, &[alert("firing", "a", 1)]), 200);
    assert_eq!(receiver.post(TOKEN, &[alert("firing", "b", 2)]), 200);
    let both = grafana_topics(&broker);
    assert_eq!(both[0].1["summary"], "a took 1s; b took 2s", "{both:?}");

    drop(receiver);
    broker.restart();
    let receiver = GrafanaReceiver::start(&broker, &d);
    assert_eq!(receiver.post(TOKEN, &[alert("resolved", "a", 1)]), 200);
    let one = grafana_topics(&broker);
    assert_eq!(
        one[0].1["summary"], "b took 2s",
        "a restart forgets no firing set: {one:?}"
    );
    assert_eq!(one[0].1["since"], both[0].1["since"]);

    assert_eq!(receiver.post(TOKEN, &[alert("resolved", "b", 2)]), 200);
    assert_eq!(grafana_topics(&broker), vec![]);
}

#[test_id(tzts7q3)]
#[test]
fn a_notification_the_broker_did_not_take_or_without_the_token_is_refused() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-refused"));
    let receiver = GrafanaReceiver::start(&broker, &d);

    // Longer than the receiver reads before it refuses, so bytes are always left over.
    let unread = vec![alert("firing", "a", 1); 1000];
    assert_eq!(receiver.post("wrong", &unread), 401);
    assert_eq!(grafana_topics(&broker), vec![]);

    broker.stop();
    assert_eq!(
        receiver.post(TOKEN, &[alert("firing", "a", 1)]),
        503,
        "so Grafana sends it again"
    );
    broker.restart();
    let mut rejoined = testkit::broker::Subscriber::to(broker.socket(), &["publisher/+"]);
    rejoined.recv();
    assert_eq!(receiver.post(TOKEN, &[alert("firing", "a", 1)]), 200);
    assert_eq!(grafana_topics(&broker).len(), 1);
}

/// A Grafana that answers every rules request with `rules`; returns its address.
fn fake_grafana(rules: Value) -> String {
    use std::io::{BufRead as _, Write as _};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let body = serde_json::json!({"status": "success", "data": {"groups": [{"rules": rules}]}});
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = String::new();
            let mut login = false;
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                // base64 of "admin:admin-secret"
                login |= line.trim_end().ends_with("Basic YWRtaW46YWRtaW4tc2VjcmV0");
                line.clear();
            }
            let (status, body) = match login {
                true => ("200 OK", body.to_string()),
                false => ("401 Unauthorized", String::new()),
            };
            let _ = write!(
                &stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    addr
}

#[test_id(tg9rec1)]
#[test]
fn an_alarm_grafana_no_longer_reports_firing_is_cleared_at_the_receivers_next_start() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-ended"));
    let receiver = GrafanaReceiver::start(&broker, &d);
    for rule in ["resolved", "removed", "firing", "unevaluated"] {
        let mut firing = alert("firing", rule, 1);
        firing["labels"]["spira_rule"] = serde_json::json!(rule);
        assert_eq!(receiver.post(TOKEN, &[firing]), 200);
    }
    assert_eq!(grafana_topics(&broker).len(), 4);
    drop(receiver);

    let rule = |uid: &str, state: &str, evaluated: &str| serde_json::json!({"labels": {"spira_rule": uid}, "state": state, "lastEvaluation": evaluated});
    let grafana = fake_grafana(serde_json::json!([
        rule("resolved", "inactive", "2026-12-20T00:00:00Z"),
        rule("firing", "firing", "2026-12-20T00:00:00Z"),
        rule("unevaluated", "inactive", "0001-01-01T00:00:00Z"),
    ]));
    let _receiver = GrafanaReceiver::start_beside(&broker, &d, &grafana);

    // Wait for the state file, written only after the broker has taken every clear.
    let state: Value = testkit::await_file(
        &d.join("grafana-alarms.json"),
        Duration::from_secs(30),
        |p| {
            let state: Value = serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok()?;
            (state.as_object()?.len() < 4).then_some(state)
        },
    );
    let mut held: Vec<String> = grafana_topics(&broker)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    held.sort();
    assert_eq!(held, ["alarm/grafana/firing", "alarm/grafana/unevaluated"]);
    assert_eq!(
        state.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["firing", "unevaluated"]
    );
}

#[test_id(tau1la4)]
#[test]
fn a_broker_that_lost_a_firing_rule_is_told_again_with_no_new_notification() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-again"));
    let receiver = GrafanaReceiver::start(&broker, &d);
    assert_eq!(receiver.post(TOKEN, &[alert("firing", "a", 1)]), 200);
    let first = grafana_topics(&broker);

    broker.restart();

    let mut heard = testkit::broker::Subscriber::to(broker.socket(), &["alarm/grafana/+"]);
    assert_eq!(heard.recv().topic, first[0].0);
    assert_eq!(grafana_topics(&broker), first);
}

#[test_id(tiyy0gb)]
#[test]
fn a_request_that_never_finishes_is_answered_and_dropped() {
    use std::io::{Read as _, Write as _};
    let (broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-slow"));
    let receiver = GrafanaReceiver::start(&broker, &d);
    let mut stream = std::net::TcpStream::connect(&receiver.addr).unwrap();
    stream.write_all(b"POST /grafana HTTP/1.1\r\n").unwrap();

    let mut reply = String::new();
    stream.read_to_string(&mut reply).unwrap();

    assert!(reply.starts_with("HTTP/1.1 400 "), "{reply:?}");
}

#[test_id(tolthnq)]
#[test]
fn activation_on_the_shipped_list_clears_what_the_host_checks_left_held_and_keeps_what_still_raises(
) {
    let (broker, d) = (
        Broker::up(),
        testkit::TempDir::new("incident-retired-host-checks"),
    );
    let shipped = testkit::manifest_dir().join("../spira/retired-alarms");
    let activated = Activated::listing(&broker, &d, &std::fs::read_to_string(shipped).unwrap());
    for reference in [
        "incident:pressure-disk-free-data",
        "incident:slow-query",
        "incident:lifecycle-rowless-beads",
        "incident:unit-drift",
        "reconciler:main-health",
    ] {
        activated.raise(reference);
    }
    assert_eq!(activated.held().len(), 5);

    let out = activated.clear_retired();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(activated.held(), ["reconciler:main-health"]);
}

/// `incident` run as activation runs it, over `d` as its run directory.
struct Activated<'a> {
    d: &'a testkit::TempDir,
    env: Vec<(String, String)>,
    socket: PathBuf,
}

impl<'a> Activated<'a> {
    fn on(broker: &Broker, d: &'a testkit::TempDir) -> Self {
        let made_up = "# made up\nincident:retired-example\nincident:retired-family:*\n";
        Self::listing(broker, d, made_up)
    }

    fn listing(broker: &Broker, d: &'a testkit::TempDir, list: &str) -> Self {
        let env = spira_config::process::fixture_metrics_env(
            d,
            "",
            &[
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_RUN", d.path().to_str().unwrap()),
                ("SPIRA_PUB_CONNECT_DEADLINE_MS", "60000"),
            ],
        );
        std::fs::create_dir_all(d.join("release/bin")).unwrap();
        testkit::pinned_tools_in(d.path());
        // The release's own harness home, as activation runs it, shipping `list`.
        let home = d.join("release/spira");
        std::fs::create_dir_all(&home).unwrap();
        let mut env: Vec<_> = env.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
        for (_, v) in env.iter_mut().filter(|(k, _)| k == "SPIRA_HOME") {
            for entry in std::fs::read_dir(&*v).unwrap().map(Result::unwrap) {
                if entry.file_name() != incident::alarm::RETIRED_FILE {
                    std::os::unix::fs::symlink(entry.path(), home.join(entry.file_name())).unwrap();
                }
            }
            *v = home.display().to_string();
        }
        std::fs::write(home.join(incident::alarm::RETIRED_FILE), list).unwrap();
        Activated {
            d,
            env,
            socket: broker.socket().to_path_buf(),
        }
    }

    fn run(&self, args: &[&str], reference: &str) -> Output {
        std::process::Command::new(testkit::bin_exe("incident"))
            .args(args)
            .env_cleared()
            .envs(self.env.clone())
            .env("SPIRA_RELEASE", self.d.join("release"))
            .env("HOME", self.d.path())
            .env("SPIRA_INCIDENT_REF", reference)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }

    fn raise(&self, reference: &str) {
        hold(
            &Patient(self.socket.clone()),
            &self.d.join("incident-alarms.tsv"),
            reference,
        );
    }

    fn clear_retired(&self) -> Output {
        self.run(&["clear-retired"], "")
    }

    fn held(&self) -> Vec<String> {
        let state = std::fs::read_to_string(self.d.join("incident-alarms.tsv")).unwrap();
        let mut held = incident::alarm::references(&state);
        held.sort();
        held
    }
}

const RETIRED: [&str; 3] = [
    "incident:kept-example",
    "incident:retired-example",
    "incident:retired-family:builder",
];

#[test_id(t3ozm6s)]
#[test]
fn activation_clears_the_held_alarms_the_list_retires_and_leaves_the_others() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("incident-retired"));
    let activated = Activated::on(&broker, &d);
    for reference in RETIRED {
        activated.raise(reference);
    }
    let before = alarms(&broker);
    assert_eq!(before.len(), 3, "{before:?}");

    let out = activated.clear_retired();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(activated.held(), ["incident:kept-example"]);
    let kept: Vec<_> = before
        .into_iter()
        .filter(|(t, _)| t == "alarm/incident:kept-example")
        .collect();
    assert_eq!(alarms(&broker), kept);
}

#[test_id(tsfbjem)]
#[test]
fn a_retired_alarm_whose_clear_the_broker_refuses_is_cleared_at_the_next_activation() {
    let (mut broker, d) = (
        Broker::up(),
        testkit::TempDir::new("incident-retired-refused"),
    );
    let activated = Activated::on(&broker, &d);
    for reference in RETIRED {
        activated.raise(reference);
    }
    broker.stop();

    let refused = activated.clear_retired();

    assert_eq!(refused.status.code(), Some(1), "{refused:?}");
    assert_eq!(activated.held(), RETIRED);

    broker.restart();
    let next = activated.clear_retired();

    assert!(next.status.success(), "{next:?}");
    assert_eq!(activated.held(), ["incident:kept-example"]);
}

#[test_id(tm1ac7c)]
#[test]
fn activation_on_the_shipped_list_clears_what_the_sweep_left_held_and_keeps_an_unlisted_alarm() {
    let (broker, d) = (
        Broker::up(),
        testkit::TempDir::new("incident-retired-shipped"),
    );
    let shipped = testkit::manifest_dir().join("../spira/retired-alarms");
    let activated = Activated::listing(&broker, &d, &std::fs::read_to_string(shipped).unwrap());
    for reference in [
        "incident:hel-oldest-unsent",
        "incident:idle-while-ready:builder",
        "incident:session-leftover-volume-v1",
        "incident:sccache-wedge",
        "reconciler:kept-example",
    ] {
        activated.raise(reference);
    }
    assert_eq!(activated.held().len(), 5);

    let out = activated.clear_retired();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(activated.held(), ["reconciler:kept-example"]);
}

#[test_id(tniokxv)]
#[test]
fn activation_on_the_shipped_list_clears_the_deploy_fault_queue_stall_throttle_and_drift_alarms() {
    let (broker, d) = (
        Broker::up(),
        testkit::TempDir::new("incident-retired-repairs"),
    );
    let shipped = testkit::manifest_dir().join("../spira/retired-alarms");
    let activated = Activated::listing(&broker, &d, &std::fs::read_to_string(shipped).unwrap());
    for reference in [
        "incident:deploy-fault:alpha:abc123",
        "incident:queue-throttle-stall",
        "incident:queue-throttle-engaged",
        "incident:queue-throttle-lifted",
        "incident:unit-drift",
        "incident:drift-unreadable-units",
        "reconciler:kept-example",
    ] {
        activated.raise(reference);
    }
    assert_eq!(activated.held().len(), 7);

    let out = activated.clear_retired();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(activated.held(), ["reconciler:kept-example"]);
}

#[test_id(t8fj2ws)]
#[test]
fn a_stopped_receiver_is_told_gone_to_a_subscription_to_alarms() {
    use spira_sub::core::{Core, Mode, Saved, TopicRow};

    let (broker, d) = (Broker::up(), testkit::TempDir::new("grafana-alarm-gone"));
    let mut heard = testkit::broker::Subscriber::to(broker.socket(), &["publisher/grafana-alarms"]);
    let mut receiver = GrafanaReceiver::start(&broker, &d);
    let up = heard.recv();
    let record: Value = serde_json::from_slice(&up.payload).unwrap();
    assert_eq!(record["state"], "up", "{record}");

    receiver.child.kill();
    let gone = heard.recv();

    let clock = ports::VirtualClock::new(1_000_000);
    let mut subscriber = Core::new(
        Arc::new(clock.clone()),
        Saved::default(),
        Duration::from_secs(30),
    );
    // As the store records it: the families the receiver's own record names it resident for.
    let rows = record["families"]
        .as_array()
        .unwrap()
        .iter()
        .map(|family| {
            serde_json::from_value::<TopicRow>(
                serde_json::json!({"family": family, "resident": ["grafana-alarms"]}),
            )
            .unwrap()
        })
        .collect();
    subscriber.set_topics(rows);
    subscriber
        .add("alarm/#", "", false, Mode::Spending)
        .unwrap();
    subscriber.message(&up.topic, &up.payload, true, Mode::Spending);
    subscriber.message(&gone.topic, &gone.payload, true, Mode::Spending);
    clock.advance(30_000);

    assert_eq!(
        subscriber.gone_notices(Mode::Spending).lines,
        ["[publisher] publisher/grafana-alarms state=gone — blinds s1"]
    );
}
