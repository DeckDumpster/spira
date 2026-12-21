use super::*;

fn seed<T: serde::Serialize>(r: &Rig<Counting>, key: &str, rec: &T) {
    r.s.contract()
        .create(
            key,
            state_store::Object::new(crate::control::records::encode(rec).unwrap()),
            &r.req(),
        )
        .unwrap();
}

fn ask_rec(
    id: &str,
    state: lifecycle::ask::AskState,
    at: i64,
) -> crate::control::store::asks::AskRecord {
    let mut row = lifecycle::ask::AskRow::open(id, None);
    row.state = state;
    crate::control::store::asks::AskRecord {
        row,
        subject: None,
        opened_at: at,
        closed_at: None,
        class: None,
    }
}

fn reads_of(r: &Rig<Counting>) -> Vec<(&'static str, String)> {
    r.s.contract()
        .backend()
        .take()
        .into_iter()
        .map(|(k, p, _)| (k, p))
        .collect()
}

/// law: a list reads the live set. `list-asks` over many closed asks reads the OPEN state index
/// only, and `--state ALL` still answers every ask.
#[test_id(tb7o6w2)]
#[test]
fn list_asks_reads_only_the_open_asks_and_all_reads_every_one() {
    use lifecycle::ask::AskState;
    let r = Rig::on(Counting::default(), &clock());
    for i in 0..300 {
        let s = if i % 2 == 0 {
            AskState::Answered
        } else {
            AskState::DefaultTaken
        };
        seed(
            &r,
            &keys::ask(&format!("a-{i:03}")),
            &ask_rec(&format!("a-{i:03}"), s, 1_000 + i),
        );
    }
    seed(
        &r,
        &keys::ask("a-z2"),
        &ask_rec("a-z2", AskState::Open, 5_000),
    );
    seed(
        &r,
        &keys::ask("a-z1"),
        &ask_rec("a-z1", AskState::Open, 4_000),
    );
    reads_of(&r);
    let (rc, out) = r.lc(&["list-asks"]);
    assert_eq!(rc, 0, "{out}");
    let rows: serde_json::Value = serde_json::from_str(&out).unwrap();
    let ids: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["ask_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["a-z1", "a-z2"]);
    let reads = reads_of(&r);
    assert!(
        reads
            .iter()
            .any(|(k, p)| *k == "range_in_state" && p == "asks/Open"),
        "{reads:?}"
    );
    assert!(!reads.iter().any(|(k, _)| *k == "range"), "{reads:?}");
    let (rc, out) = r.lc(&["list-asks", "--state", "ALL"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&out)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        302
    );
}

/// `list-asks --ids` reads the named asks by key, in any state, and ranges nothing.
#[test_id(twtb9r4)]
#[test]
fn list_asks_by_id_reads_the_named_asks_and_ranges_no_other() {
    use lifecycle::ask::AskState;
    let r = Rig::on(Counting::default(), &clock());
    for (id, state) in [
        ("a-1", AskState::Open),
        ("a-2", AskState::Answered),
        ("a-3", AskState::Answered),
    ] {
        seed(&r, &keys::ask(id), &ask_rec(id, state, 1_000));
    }
    reads_of(&r);
    let named = |argv: &[&str]| -> Vec<(String, String)> {
        let (rc, out) = r.lc(argv);
        assert_eq!(rc, 0, "{out}");
        serde_json::from_str::<serde_json::Value>(&out)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|a| {
                let field = |k: &str| a[k].as_str().unwrap().to_string();
                (field("ask_id"), field("state"))
            })
            .collect()
    };
    let got = named(&["list-asks", "--bare", "--ids", "a-2,a-1,a-9"]);
    assert_eq!(
        got,
        [
            ("a-1".to_string(), "OPEN".to_string()),
            ("a-2".to_string(), "ANSWERED".to_string())
        ]
    );
    let reads = reads_of(&r);
    assert!(
        !reads.iter().any(|(k, _)| k.starts_with("range")),
        "{reads:?}"
    );
    assert!(named(&["list-asks", "--ids", "none"]).is_empty());
    assert_eq!(
        named(&["list-asks", "--ids", "a-1,a-2", "--state", "OPEN"]).len(),
        1
    );
}

/// law: a list reads the live set. `mending list --live` over many returned rows ranges the
/// WAITING and MENDING state indexes only, and reads no ask.
#[test_id(tz3xcw0)]
#[test]
fn mending_list_live_reads_only_the_waiting_and_mending_rows() {
    use lifecycle::mending::MendingState;
    let r = Rig::on(Counting::default(), &clock());
    for i in 0..300 {
        let mut rec = crate::control::store::mending::MendingRecord::failed(
            "b-old",
            1,
            &format!("s{i:03}"),
            1_000 + i,
        );
        rec.row.state = MendingState::Returned;
        seed(&r, &keys::mending(&rec.row.key()), &rec);
    }
    let waiting = crate::control::store::mending::MendingRecord::failed("b-1", 1, "unit", 2_000);
    seed(&r, &keys::mending(&waiting.row.key()), &waiting);
    let mut mending =
        crate::control::store::mending::MendingRecord::failed("b-1", 1, "lint", 3_000);
    mending.row.state = MendingState::Mending;
    seed(&r, &keys::mending(&mending.row.key()), &mending);
    reads_of(&r);
    let (rc, out) = r.lc(&["mending", "list", "--live"]);
    assert_eq!(rc, 0, "{out}");
    let rows: serde_json::Value = serde_json::from_str(&out).unwrap();
    let got: Vec<&str> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["suite"].as_str().unwrap())
        .collect();
    assert_eq!(got, ["unit", "lint"]);
    let reads = reads_of(&r);
    assert!(
        !reads
            .iter()
            .any(|(k, p)| *k == "range" && p.starts_with("mendings/")),
        "{reads:?}"
    );
    assert!(
        reads
            .iter()
            .filter(|(k, _)| *k == "range_in_state")
            .all(|(_, p)| p == "mendings/Waiting" || p == "mendings/Mending"),
        "{reads:?}"
    );
    assert!(
        !reads.iter().any(|(_, p)| p.starts_with("asks/")),
        "{reads:?}"
    );
}
