//! What a served content write says on `bead/<id>/content`.

use testkit::broker::{Broker, Subscriber};
use testkit::filing_store::FilingStore;

fn filed(store: &FilingStore, title: &str) -> String {
    store
        .ok(&[
            "content",
            "create",
            title,
            "--silent",
            "-l",
            "spira,repo:demo,skuld",
            "-d",
            "x",
        ])
        .trim()
        .to_string()
}

fn heard(ears: &mut Subscriber) -> (String, serde_json::Value) {
    let said = ears.recv();
    let payload = serde_json::from_slice(&said.payload).expect("a json payload");
    (said.topic, payload)
}

#[test_id(tz3h9qd)]
#[test]
fn a_lifecycle_close_and_a_gate_check_each_say_the_beads_status() {
    let broker = Broker::up();
    let store = FilingStore::serving(
        "content-said",
        &[
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
            ("SPIRA_PUB_CONNECT_DEADLINE_MS", "60000"),
            ("SPIRA_RUNES", r#"["builder","skuld"]"#),
            ("SPIRA_SKULD_LABEL", "skuld"),
        ],
    );
    let mut ears = Subscriber::to(broker.socket(), &["bead/+/content"]);
    let said = |id: &str, status: &str| {
        (
            format!("bead/{id}/content"),
            serde_json::json!({ "status": status }),
        )
    };
    let id = filed(&store, "closed by its lifecycle row");
    store.ok(&["close", &id, "--reason", "done by hand"]);
    assert_eq!(heard(&mut ears), said(&id, "closed"));

    let gate = filed(&store, "a timer gate");
    store.content_sql(&format!(
        "UPDATE issues SET issue_type = 'gate', await_type = 'timer', timeout_ns = 1 WHERE id = '{gate}'"
    ));
    store.ok(&["content", "gate", "check", "--type", "timer"]);
    assert_eq!(heard(&mut ears), said(&gate, "closed"));
}
