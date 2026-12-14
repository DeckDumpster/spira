// covers: incident/src/alarm.rs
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
    let run = |args: &[&str]| {
        std::process::Command::new(testkit::bin_exe("incident"))
            .args(args)
            .env_clear()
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
    let run = |title: &str| {
        let out = std::process::Command::new(testkit::bin_exe("incident"))
            .args(["alarm", title, "-"])
            .stdin(std::process::Stdio::null())
            .env_clear()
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
