//! `submission-provision` registered from its own declaration alone and driven through the
//! engine, over a journal holding the rows the previous runtime wrote.

use std::sync::{Arc, Mutex};

use conditions::{Standing, Watching};
use deciders::submission_provision as sp;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;

use super::registration;

const DECLARATION: &str = include_str!("../task.toml");
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_TAILSCALE", "true"),
    ("SPIRA_SUBMISSION_PORT", "587"),
    ("SPIRA_SUBMISSION_ADDR", ""),
    ("SPIRA_SUBMISSION_CERT", ""),
    ("SPIRA_SUBMISSION_KEY", ""),
    ("SPIRA_SUBMISSION_PASSWORD_FILE", ""),
    ("SPIRA_SUBMISSION_FROM", ""),
    ("SPIRA_SUBMISSION_USER", "u"),
    ("SPIRA_SUBMISSION_RCPT_DOMAIN", "x"),
    ("SPIRA_SUBMISSION_USERS_FILE", ""),
    ("SPIRA_INSTANCE", "i"),
];

fn healthy() -> sp::Snapshot {
    sp::Snapshot {
        plan: sp::Plan {
            port: "587".into(),
            addr: "100.64.0.9".into(),
            cert: "c.pem".into(),
            key: "k.pem".into(),
            password_file: "pw".into(),
            from: "f@x".into(),
            user: "u".into(),
            rcpt_domain: "x".into(),
            users_file: "users".into(),
            unit: "submission".into(),
        },
        tailnet_ip: Some("100.64.0.9".into()),
        dns_name: Some("host.ts.net".into()),
        cert_days: Some(60),
        iface: Some("tailscale0".into()),
        day: "2026-12-09".into(),
        ..sp::Snapshot::default()
    }
}

type Shared = Arc<Mutex<sp::Snapshot>>;

fn rig(snapshot: &Shared) -> (TaskRig, &'static str, runtime::event::EventKind) {
    let (_, reg) = registration::<sp::Decide>(DECLARATION, CONFIG);
    let (_, stream, tick) = task_kernel::decide::boot(sp::NAME);
    let seen = snapshot.clone();
    let rig = TaskRig::new(1, reg)
        .expect("the row boots from its declaration")
        .double(sp::OBSERVE, move |_| {
            Ok(serde_json::to_string(&*seen.lock().unwrap()).unwrap())
        })
        .double(sp::CERT_RENEW, |_| Ok("renewed".into()))
        .double(sp::CONFIG_SET, |_| Ok("set".into()))
        .double(sp::PASSWORD_WRITE, |_| Ok("written".into()))
        .double(sp::FIREWALL_OPEN, |_| Ok("opened".into()))
        .double(sp::UNIT_RESTART, |_| Ok("reloaded".into()))
        .double("watch.publish", |_| Ok(String::new()));
    (rig, stream, tick)
}

fn count(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

fn woken(rig: &mut TaskRig, stream: &str, tick: &runtime::event::EventKind) {
    rig.tick(stream, tick.clone()).expect("the wake runs");
    rig.advance(0).expect("the turns that follow run");
}

#[test_id(tnnsc35)]
#[test]
fn a_woken_task_renews_a_due_certificate_and_reloads_the_source_once() {
    let snapshot: Shared = Arc::new(Mutex::new(sp::Snapshot {
        cert_days: Some(1),
        ..healthy()
    }));
    let (mut rig, stream, tick) = rig(&snapshot);
    woken(&mut rig, stream, &tick);
    assert_eq!(count(&rig, sp::OBSERVE), 1);
    assert_eq!(count(&rig, sp::CERT_RENEW), 1);
    assert_eq!(count(&rig, sp::UNIT_RESTART), 1);
    assert_eq!(count(&rig, sp::CONFIG_SET), 0);
}

#[test_id(t6na7rk)]
#[test]
fn every_value_set_has_an_answer_before_the_source_is_reloaded() {
    let mut s = healthy();
    s.plan.cert = String::new();
    s.plan.key = String::new();
    let snapshot: Shared = Arc::new(Mutex::new(s));
    let (mut rig, stream, tick) = rig(&snapshot);
    woken(&mut rig, stream, &tick);
    assert_eq!(count(&rig, sp::CONFIG_SET), 2);
    assert_eq!(count(&rig, sp::UNIT_RESTART), 1);
}

/// The rows the previous runtime journaled: the machine's state and the conditions it held.
fn written_rows(state: &str, watch: &Watching) -> Vec<StateRow> {
    [
        ("state", format!("\"{state}\"")),
        ("watch", serde_json::to_string(watch).unwrap()),
    ]
    .into_iter()
    .map(|(skey, value)| StateRow {
        task: sp::NAME.into(),
        skey: skey.into(),
        value,
        at: 0,
    })
    .collect()
}

#[test_id(tecl9wx)]
#[test]
fn the_conditions_the_previous_runtime_held_are_resumed_and_cleared_when_the_tailnet_is_back() {
    let mut watch = Watching::default();
    watch.pass(
        sp::NAME,
        vec![Standing {
            id: "tailscale".into(),
            subject: "all".into(),
            line: "P1 tailscale is not up".into(),
        }],
        1_000,
    );
    let snapshot: Shared = Arc::new(Mutex::new(healthy()));
    let (mut rig, stream, tick) = rig(&snapshot);
    rig.journal
        .commit(&Turn {
            state: written_rows("setting", &watch),
            tasks: [sp::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the rows are stored");
    let (_, reg) = registration::<sp::Decide>(DECLARATION, CONFIG);
    rig.reopen(reg).expect("the runtime restarts");
    woken(&mut rig, stream, &tick);
    let said: Vec<serde_json::Value> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "watch.publish")
        .map(|q| serde_json::from_str(&q.input).unwrap())
        .collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0]["clear"], serde_json::json!(["all"]));
    assert_eq!(count(&rig, sp::UNIT_RESTART), 0);
}

#[test_id(ta5ycpr)]
#[test]
fn a_set_in_flight_at_the_restart_is_lost_and_the_task_asks_the_observe_again() {
    let mut s = healthy();
    s.plan.cert = String::new();
    let snapshot: Shared = Arc::new(Mutex::new(s));
    let (mut rig, stream, tick) = rig(&snapshot);
    rig.journal
        .commit(&Turn {
            state: written_rows("setting", &Watching::default()),
            tasks: [sp::NAME.to_string()].into(),
            ..Turn::default()
        })
        .expect("the rows are stored");
    let (_, reg) = registration::<sp::Decide>(DECLARATION, CONFIG);
    rig.reopen(reg).expect("the runtime restarts");
    woken(&mut rig, stream, &tick);
    assert_eq!(count(&rig, sp::OBSERVE), 1);
    assert_eq!(count(&rig, sp::CONFIG_SET), 1);
}

#[test_id(t6ojf0u)]
#[test]
fn with_tailscale_off_the_row_boots_from_its_declaration_and_a_wake_asks_the_host_nothing() {
    let config: Vec<(&str, &str)> = CONFIG
        .iter()
        .map(|(k, v)| (*k, if *k == "SPIRA_TAILSCALE" { "false" } else { v }))
        .collect();
    let (_, reg) = registration::<sp::Decide>(DECLARATION, &config);
    let (_, stream, tick) = task_kernel::decide::boot(sp::NAME);
    let mut rig = TaskRig::new(1, reg)
        .expect("the row boots from its declaration")
        .double("watch.publish", |_| Ok(String::new()));
    woken(&mut rig, stream, &tick);
    assert!(rig.requested().is_empty(), "{:?}", rig.requested());
}
