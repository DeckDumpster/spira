//! `batch-landed` through the scheduler's own call path: the row composed from its declaration,
//! the engine reading the batches from a served `spira-lc` store, a double of `source-reconciler`
//! saying the head is on its landing ref, and the landing it requests sent to that store. The
//! served store cannot complete a landing (it has no content store to settle a member's
//! reference against), so the landing is judged by the call the store was sent, made under the
//! task's name as the runtime runs a task's effects.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;

use runtime::event::EventKind;
use runtime::ports::task_scope::as_task;
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
const TIP: &str = "1111111111111111111111111111111111111111";
const HEAD: &str = "2222222222222222222222222222222222222222";

fn rig(store: &LcStore, on_ref: bool) -> (TaskRig, &'static str, EventKind) {
    let (declared, reg) = registration::<deciders::batch_landed::Decide>(
        DECLARATION,
        &[
            ("SPIRA_RUNTIME_RECONCILER_BACKSTOP_SECS", "60"),
            ("SPIRA_RECONCILER_INEFFECTUAL_HANDOFF", "3"),
            ("SPIRA_RECONCILER_GRACE_SECS", "600"),
            ("SPIRA_INCIDENT_PRIORITY", "3"),
            ("SPIRA_INCIDENT_LABEL", "incident"),
            ("SPIRA_SCOPE_LABEL", "spira-test"),
        ],
    );
    let (_, stream, tick) = task_kernel::decide::boot(&declared.name);
    let socket = store.socket().to_path_buf();
    let task = declared.name.clone();
    let facts = StoreFacts {
        lc_socket: socket.clone(),
        bound: FETCH_BOUND,
    };
    let rig = TaskRig::new(1, reg)
        .expect("the row boots")
        .with_facts(Arc::new(facts))
        .double(deciders::reconciler_wire::ANCESTRY_READ, move |input| {
            ancestry(input, on_ref)
        })
        .double("store.call", move |input| {
            as_task(&task, || store_call(&socket, FETCH_BOUND, input))
        });
    (rig, stream, tick)
}

/// The source's double: every batch it is asked about is on the landing ref, or none is.
fn ancestry(input: &str, on_ref: bool) -> Result<String, String> {
    let asked: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let batches: Vec<_> = asked["batches"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|b| serde_json::json!({"batch": b, "landref": "main", "on_ref": on_ref}))
        .collect();
    Ok(serde_json::json!({ "batches": batches }).to_string())
}

fn event(store: &LcStore, machine: &str, key: &str, expect: &str, version: &str, kind: &str) {
    store.ok(&[
        "event",
        machine,
        key,
        "--expect",
        expect,
        "--version",
        version,
        "--actor",
        "test",
        "--kind",
        kind,
    ]);
}

/// A GREEN batch `b-1` whose one member is certified at `TIP` and whose head is `HEAD`.
fn green_batch(store: &LcStore) {
    store.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#;
    event(store, "bead", "sp-a", "READY", "0", claim);
    let submit = format!(r#"{{"Submit":{{"tip":"{TIP}"}}}}"#);
    event(store, "bead", "sp-a", "WORKING", "1", &submit);
    let pass = format!(r#"{{"GatePass":{{"tip":"{TIP}","gate_key":"k1"}}}}"#);
    event(store, "bead", "sp-a", "SUBMITTED", "2", &pass);
    store.ok(&[
        "cut",
        "b-1",
        "--repo",
        "spira",
        "--head",
        HEAD,
        "--base",
        "B",
        "--members",
        &format!("sp-a:{TIP}"),
        "--actor",
        "test",
    ]);
    event(
        store,
        "batch",
        "b-1",
        "OPEN",
        "1",
        r#"{"CiStarted":{"run":"r1"}}"#,
    );
    event(store, "batch", "b-1", "CI_RUNNING", "2", r#""Green""#);
}

fn batch(store: &LcStore) -> serde_json::Value {
    serde_json::from_str(&store.ok(&["show-batch", "b-1"])).expect("show-batch is json")
}

fn turn(rig: &mut TaskRig, stream: &'static str, tick: EventKind) {
    rig.tick(stream, tick).expect("the tick runs");
    rig.advance(0)
        .expect("the read is answered and the step taken");
}

#[test_id(t5f8fmg)]
#[test]
fn a_green_batch_whose_head_the_source_reports_landed_is_sent_to_the_store_to_land_under_the_reconcilers_name(
) {
    let store = LcStore::serving("batch-landed-it");
    green_batch(&store);
    let read = batch(&store);
    assert_eq!(read["state"], "GREEN");
    let (mut rig, stream, tick) = rig(&store, true);
    turn(&mut rig, stream, tick);
    let landed: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name == "store.call")
        .map(|q| decider::store_argv(&q.input).expect("an argv"))
        .collect();
    let version = read["version"].to_string();
    assert_eq!(
        landed,
        [[
            "land",
            "b-1",
            "--expect",
            "GREEN",
            "--version",
            version.as_str(),
            "--actor",
            "reconciler",
            "--sha",
            HEAD
        ]]
    );
}

#[test_id(tmyefrc)]
#[test]
fn every_store_read_a_landing_turn_makes_falls_under_a_prefix_its_declaration_names() {
    let store = LcStore::serving("batch-landed-it-reads");
    green_batch(&store);
    let (mut rig, stream, tick) = rig(&store, true);
    turn(&mut rig, stream, tick);
    assert!(
        rig.requested().iter().any(|q| q.name == "store.call"),
        "the landing is sent to the store"
    );
    let declared = task_declaration::parse(DECLARATION).expect("the declaration parses");
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(
        read.contains(&"batches/".to_string()),
        "the store recorded no batches/ read under {}: {read:?}",
        declared.name
    );
    assert_eq!(
        undeclared,
        Vec::<String>::new(),
        "{} read these store prefixes and its task.toml names none of them as a wake or a read",
        declared.name
    );
}

#[test_id(thx1969)]
#[test]
fn a_green_batch_whose_head_is_not_on_the_landing_ref_stays_green() {
    let store = LcStore::serving("batch-landed-it-off");
    green_batch(&store);
    let (mut rig, stream, tick) = rig(&store, false);
    turn(&mut rig, stream, tick);
    assert!(rig.requested().iter().all(|q| q.name != "store.call"));
    assert_eq!(batch(&store)["state"], "GREEN");
}

#[test_id(tkpjmmo)]
#[test]
fn a_caller_of_a_served_store_the_host_has_stalled_is_kept_waiting_and_then_answered() {
    let store = LcStore::serving("batch-landed-it-stalled");
    green_batch(&store);
    let stalled = store.stall();
    let call = UnixStream::connect(store.socket()).expect("the store's socket");
    call.set_read_timeout(Some(testkit::clock_relay::CAP))
        .expect("a bounded read");
    writeln!(&call, r#"["show-batch","b-1"]"#).expect("the call is sent");
    let mut answer = BufReader::new(&call);
    answer
        .read_exact(&mut [0])
        .expect("something arrives while the server is stopped, so no read bound expires");
    drop(stalled);
    let (mut head, mut body) = (String::new(), String::new());
    answer.read_line(&mut head).expect("the head");
    answer.read_to_string(&mut body).expect("the body");
    assert!(body.contains("GREEN"), "{head}{body}");
}
