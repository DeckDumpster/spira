use cockpit_collect::probes::inflight::attempt_rows;
use serde_json::Value;
use testkit::lc_store::LcStore;

const RESTARTED_AT: u64 = 4_102_444_800;

fn json(store: &LcStore, args: &[&str]) -> Value {
    serde_json::from_str(&store.ok(args)).unwrap()
}

fn placement_of(list: &Value, id: &str) -> Value {
    list["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["attempt_id"] == id)
        .unwrap_or_else(|| panic!("{id} not listed: {list}"))["placement"]
        .clone()
}

#[test_id(t2mepz5)]
#[test]
fn two_attempts_behind_one_adapter_keep_their_own_placements_through_a_controller_restart() {
    let mut store = LcStore::serving("placement-restart");
    let mut ids = Vec::new();
    for (slot, alloc, engine, model) in [
        ("slot-a", "ws-a", "claude", "m-1"),
        ("slot-b", "ws-b", "codex", "m-2"),
    ] {
        let id = json(
            &store,
            &[
                "reserve-attempt",
                "--rune",
                "builder",
                "--worker",
                "local",
                "--slot",
                slot,
            ],
        )["attempt_id"]
            .as_str()
            .unwrap()
            .to_string();
        store.ok(&["executor-attempt", &id, "--executor", "far"]);
        store.ok(&["start-attempt", &id]);
        store.ok(&["run-attempt", &id]);
        store.ok(&[
            "place-attempt",
            &id,
            "--allocation",
            alloc,
            "--engine",
            engine,
            "--model",
            model,
        ]);
        ids.push(id);
    }
    let want = |alloc: &str, engine: &str, model: &str| serde_json::json!({"allocation": alloc, "engine": engine, "model": model});
    let before = json(&store, &["list-attempts"]);
    assert_eq!(
        placement_of(&before, &ids[0]),
        want("ws-a", "claude", "m-1")
    );
    assert_eq!(placement_of(&before, &ids[1]), want("ws-b", "codex", "m-2"));

    store.serve_again_at(RESTARTED_AT);

    let shown = json(&store, &["show-attempt", &ids[1]]);
    assert_eq!(shown["placement"], want("ws-b", "codex", "m-2"));
    let listed = store.ok(&["list-attempts"]);
    let after: Value = serde_json::from_str(&listed).unwrap();
    assert_eq!(placement_of(&after, &ids[0]), want("ws-a", "claude", "m-1"));
    assert_eq!(placement_of(&after, &ids[1]), want("ws-b", "codex", "m-2"));

    let rows = attempt_rows(&listed, &|_| Some("persona-model".into())).unwrap();
    let details: Vec<&str> = rows.iter().map(|r| r.detail.as_str()).collect();
    assert_eq!(
        details,
        [
            "builder ws-a slot-a running claude/m-1",
            "builder ws-b slot-b running codex/m-2"
        ]
    );
}
