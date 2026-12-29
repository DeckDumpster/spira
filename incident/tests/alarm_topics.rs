// covers: incident/src/alarm.rs incident/src/grafana.rs
//! An incident alarm's standing condition as one retained value on `alarm/<reference>`, against a
//! real broker.
#[macro_use]
extern crate spira_test_id;

use incident::alarm::REMINDER_S;
use incident::alarm::{clear, note, raise, Raised, Retain};
use incident::intake::{now_epoch, Env};
use incident::ports::Mailer;
use incident::real::RealClock;
use incident::recovery::ended;
use runtime::ports::{os_seed, SeededRng, VirtualClock, WallClock};
use runtime::units::{Exit, ScriptedUnits, UnitFacts, UnitState};
use serde_json::Value;
use spira_pub::report::retain_within;
use spira_pub::{topics, Ended};
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::sync::Arc;
use std::time::Duration;
use testkit::broker::Broker;
use testkit::held_lane::HeldLane;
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

#[test_id(tsvw9na)]
#[test]
fn a_standing_alarm_is_one_retained_value_until_it_is_cleared() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-topic"));
    let writer = on(&broker);
    let state = d.join("incident-alarms.tsv");

    broker.stop();
    assert!(
        note(&writer, &state, REFERENCE, "DOLT DROP 3/min").is_err(),
        "a due alarm the broker did not take is not noted"
    );
    assert_eq!(
        std::fs::read_to_string(&state).ok(),
        None,
        "and is not remembered"
    );
    broker.restart();

    assert_eq!(
        note(&writer, &state, REFERENCE, "DOLT DROP 3/min"),
        Ok(true),
        "so the detector's next call raises it"
    );
    let first = alarms(&broker);
    let [(topic, value)] = first.as_slice() else {
        panic!("one alarm: {first:?}")
    };
    assert_eq!(
        (topic.as_str(), value["text"].as_str()),
        (TOPIC, Some("DOLT DROP 3/min"))
    );
    assert!(
        value["since"].as_i64().is_some_and(|s| s > 0) && value["at"] == value["since"],
        "{value}"
    );

    assert_eq!(
        note(&writer, &state, REFERENCE, "DOLT DROP 9/min"),
        Ok(false)
    );
    assert_eq!(
        alarms(&broker),
        first,
        "the same condition is the same value"
    );

    broker.stop();
    assert_eq!(
        note(&writer, &state, REFERENCE, "DOLT DROP 9/min"),
        Ok(false),
        "an alarm already taken costs a stopped broker nothing"
    );
    broker.restart();
    assert_eq!(
        note(&writer, &state, REFERENCE, "DOLT DROP 9/min"),
        Ok(false)
    );
    assert_eq!(
        alarms(&broker),
        first,
        "a broker that lost the alarm is told by the next call"
    );

    assert_eq!(clear(&writer, &state, REFERENCE), Ok(()));
    assert_eq!(alarms(&broker), vec![]);
    assert_eq!(
        std::fs::read_to_string(&state).unwrap(),
        "",
        "the state entry is dropped"
    );
    assert_eq!(
        note(&writer, &state, REFERENCE, "DOLT DROP"),
        Ok(true),
        "a condition that returns is noted at once"
    );
}

#[test_id(t6gbidb)]
#[test]
fn a_clear_the_broker_never_took_keeps_the_entry_for_another_try() {
    let (mut broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-clear"));
    let writer = on(&broker);
    let state = d.join("incident-alarms.tsv");
    note(&writer, &state, REFERENCE, "DOLT DROP").unwrap();
    broker.stop();

    assert!(clear(&writer, &state, REFERENCE).is_err());

    assert!(std::fs::read_to_string(&state)
        .unwrap()
        .starts_with("incident:dropped/client\t"));
}

#[test_id(tkhjnms)]
#[test]
fn the_command_line_clears_the_alarm_a_detector_names() {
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
            .output()
            .unwrap()
    };
    let raised = run(&["alarm", "DOLT DROP", "-"]);
    assert_eq!(
        String::from_utf8_lossy(&raised.stdout),
        "noted\n",
        "{}",
        String::from_utf8_lossy(&raised.stderr)
    );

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

/// An intake over `dir` alone, with no database: an alarm is noted and nothing is filed.
fn intake_in(dir: &std::path::Path) -> Env {
    Env {
        db: None,
        fenrir_at: 5,
        fenrir_exempt: false,
        dedup_lookback_days: 7,
        watcher_interval_s: 1800,
        cause: "unrecorded".into(),
        labels: "spira,incident".into(),
        plan_labels: None,
        repo: Some("spira".into()),
        kind: "bug".into(),
        priority: "3".into(),
        actor: None,
        delivers_pref: None,
        sop_ledger: dir.join("applied.jsonl").display().to_string(),
        spira_run: dir.display().to_string(),
        home_repo: "spira".into(),
        known_repos: vec!["spira".into()],
        ask_label: "needs-operator".into(), // literal-ok: test fixture
        incident_label: "incident".into(),
        bus: spira_pub::report::Bus::Off,
        express: false,
        reference: Some(REFERENCE.into()),
        unit: "u.service".into(),
        path: "?".into(),
        lock_path: dir.join("incident.lock"),
        lock_wait_s: 30,
        retired_keys: vec![],
        repo_map: None,
        clear: None,
    }
}

/// The operator questions asked, as subject and body.
#[derive(Default)]
struct Recorded(std::cell::RefCell<Vec<(String, String)>>);

impl Mailer for Recorded {
    fn send_operator_question(&self, subject: &str, _: &str, body: &str) -> bool {
        self.0.borrow_mut().push((subject.into(), body.into()));
        true
    }
}

#[test_id(tj3t85y)]
#[test]
fn an_event_the_intake_holds_pages_once_at_the_threshold_and_never_when_exempt() {
    let lane = HeldLane::serving("held-fenrir");
    let config = lane.store.dir().join("config.toml");
    let mail = lane.store.dir().join("run").join("mail");
    let own = [
        ("mail", mail.clone()),
        ("mail_index", mail.join("index")),
        (
            "mail_kinds",
            testkit::manifest_dir().join("../spira/mail/kinds"),
        ),
    ];
    let text: String = std::fs::read_to_string(&config)
        .unwrap()
        .lines()
        .map(
            |l| match own.iter().find(|(k, _)| l.starts_with(&format!("{k} "))) {
                Some((k, v)) => format!("{k} = \"{}\"\n", v.display()),
                None => format!("{l}\n"),
            },
        )
        .collect();
    std::fs::write(&config, text).unwrap();
    let raise = |title: &str, exempt: &str| {
        for _ in 0..5 {
            let out = lane
                .command(&testkit::bin_exe("incident"))
                .args(["file", title, "-"])
                .env("SPIRA_FENRIR_AT", "2")
                .env("SPIRA_FENRIR_EXEMPT", exempt)
                .env("SPIRA_INCIDENT_UNIT", "spira-x.service")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
    };

    raise("the queue wedged", "");
    raise("a quiet thing", "1");

    assert!(!lane
        .beads()
        .contains("external_ref\":\"incident:the-queue-wedged"));
    let pages = operator_mail(lane.store.dir().path());
    assert_eq!(pages.len(), 1, "{pages:?}");
    assert!(
        pages[0].contains("the queue wedged")
            && pages[0].contains("recurred 2 times")
            && pages[0].contains("Filed by spira-x.service on "),
        "{}",
        pages[0]
    );
}

/// Every message in the operator's mailbox under `dir`.
fn operator_mail(dir: &std::path::Path) -> Vec<String> {
    let mut out = vec![];
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.ends_with("operator/new") || path.ends_with("operator/cur") {
            out.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap()),
            );
        } else if path.is_dir() {
            out.extend(operator_mail(&path));
        }
    }
    out
}

#[test_id(t03p3cn)]
#[test]
fn a_condition_raised_ten_times_is_noted_once() {
    let (broker, d) = (Broker::up(), testkit::TempDir::new("incident-alarm-raise"));
    let (env, writer) = (intake_in(d.path()), on(&broker));

    let mailer = Recorded::default();

    let raised: Vec<_> = (0..10)
        .map(|_| raise(&env, &writer, &mailer, &RealClock, "DOLT DROP", b"body"))
        .collect();

    assert_eq!(mailer.0.borrow().len(), 1, "{:?}", mailer.0.borrow());

    assert_eq!(raised[0], Ok(Raised::Noted));
    assert!(
        raised[1..].iter().all(|r| *r == Ok(Raised::Deduped)),
        "{raised:?}"
    );
    assert_eq!(
        alarms(&broker)
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>(),
        [TOPIC]
    );
}

#[test_id(tq31u1j)]
#[test]
fn the_command_line_says_noted_then_deduped_and_fails_when_the_broker_takes_nothing() {
    let (mut broker, d) = (
        Broker::up(),
        testkit::TempDir::new("incident-alarm-cli-raise"),
    );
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
    let run = |title: &str| {
        let out = std::process::Command::new(testkit::bin_exe("incident"))
            .args(["alarm", title, "-"])
            .stdin(std::process::Stdio::null())
            .env_cleared()
            .envs(env.clone())
            .env("SPIRA_RELEASE", d.join("release"))
            .env("HOME", d.path())
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
        )
    };

    assert_eq!(run("DOLT DROP"), (Some(0), "noted\n".into()));
    assert_eq!(run("DOLT DROP"), (Some(0), "deduped\n".into()));
    broker.stop();
    assert_eq!(run("SLOW STORE"), (Some(1), String::new()));
}

/// The alarm state file the lane's intake wrote.
fn lane_state(lane: &HeldLane) -> String {
    std::fs::read_to_string(lane.store.dir().join("run").join("incident-alarms.tsv")).unwrap()
}

/// A unit manager whose `spira-x.service` last ran to `exit` at `at_s`.
fn units(exit: i32, at_s: i64) -> ScriptedUnits {
    let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
    units.install(
        "spira-x.service",
        UnitFacts {
            state: UnitState::Inactive,
            exit: Some(Exit::Code(exit)),
            since_ms: Some((at_s * 1000) as u64),
            ..UnitFacts::absent()
        },
    );
    units
}

/// `incident <args>` in the lane's environment, `body` on its stdin.
fn incident(lane: &HeldLane, args: &[&str], body: &str) -> Output {
    let mut child = lane
        .command(&testkit::bin_exe("incident"))
        .args(args)
        .env("SPIRA_INCIDENT_UNIT", "u.service")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("incident runs");
    use std::io::Write as _;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(body.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

#[test_id(tolls23)]
#[test]
fn incident_file_on_the_home_repo_holds_an_alarm_and_creates_no_bead() {
    let lane = HeldLane::serving("held-file");
    let out = incident(&lane, &["file", "the queue wedged", "-"], "evidence");
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        answer["held"], "alarm/incident:the-queue-wedged",
        "{answer}"
    );
    assert!(answer["id"].is_null(), "{answer}");
    let held = lane.alarms();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0].0, "alarm/incident:the-queue-wedged");
    assert_eq!(lane.beads().trim(), "[]");

    let state = lane_state(&lane);
    let units = units(0, 0);
    let now = now_epoch();
    assert!(ended(&state, now, &units).references.is_empty());
    assert_eq!(
        ended(&state, now + REMINDER_S, &units).references,
        ["incident:the-queue-wedged"],
        "an event filed with no detector ends once quiet"
    );
}

#[test_id(tos7j5a)]
#[test]
fn incident_systemd_holds_the_failed_unit_as_an_alarm_and_creates_no_bead() {
    let lane = HeldLane::serving("held-systemd");
    incident(&lane, &["systemd", "spira-x.service"], "");
    let held = lane.alarms();
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0].0, "alarm/incident:spira-x.service");
    assert_eq!(lane.beads().trim(), "[]");

    let state = lane_state(&lane);
    let later = now_epoch() + 60;
    assert!(ended(&state, later, &units(1, later)).references.is_empty());
    assert_eq!(
        ended(&state, later, &units(0, later)).references,
        ["incident:spira-x.service"]
    );
    incident(&lane, &["alarm", "--clear", "incident:spira-x.service"], "");
    assert!(lane.alarms().is_empty(), "{:?}", lane.alarms());
}

#[test_id(tsmicl7)]
#[test]
fn incident_alarm_for_a_reference_whose_bead_is_closed_files_nothing() {
    let lane = HeldLane::serving("held-alarm-owner");
    let id = lane.store.ok(&[
        "content",
        "create",
        "old incident",
        "--type",
        "bug",
        "--priority",
        "3",
        "--labels",
        "incident,repo:spira",
        "--external-ref",
        "incident:drift",
        "--silent",
    ]);
    let id = id.trim();
    lane.store
        .ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    lane.store.ok(&[
        "close",
        id,
        "--reason",
        "already-fixed-by abc123",
        "--actor",
        "t",
    ]);

    let mut raise = lane.command(&testkit::bin_exe("incident"));
    let out = raise
        .args(["alarm", "drift", "-"])
        .env("SPIRA_INCIDENT_REF", "incident:drift")
        .stdin(Stdio::null())
        .output()
        .unwrap();

    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "noted\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let beads: Vec<Value> = serde_json::from_str(&lane.beads()).unwrap();
    assert_eq!(beads.len(), 1, "no second incident: {beads:?}");
    assert_eq!(lane.store.ok(&["incidents", "list"]).trim(), "[]");
}

/// `incident grafana-alarms` on a loopback port over `broker`, with its state under `dir`.
struct GrafanaReceiver {
    _child: testkit::ChildGuard,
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
        GrafanaReceiver {
            _child: child,
            addr,
        }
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
        testkit::pinned_tools_in(d.path());
        Activated { d, env }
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
        let out = self.run(&["alarm", "made up", "-"], reference);
        assert!(out.status.success(), "{out:?}");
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
        "incident:kept-example",
    ] {
        activated.raise(reference);
    }
    assert_eq!(activated.held().len(), 5);

    let out = activated.clear_retired();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(activated.held(), ["incident:kept-example"]);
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
        "incident:kept-example",
    ] {
        activated.raise(reference);
    }
    assert_eq!(activated.held().len(), 7);

    let out = activated.clear_retired();

    assert!(out.status.success(), "{out:?}");
    assert_eq!(activated.held(), ["incident:kept-example"]);
}
