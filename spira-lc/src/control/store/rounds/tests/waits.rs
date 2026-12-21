use super::*;

#[test_id(tz4n7ce)]
#[test]
fn each_waiting_item_is_on_its_repositorys_edge_and_a_closed_round_or_a_landing_moves_the_wait() {
    let r = Rig::new();
    let none = std::collections::BTreeSet::new();
    let by_pr: std::collections::BTreeSet<String> = ["spira".to_string()].into();
    let edges = |pr| -> Vec<(&str, String)> {
        let waits = r.s.waits(pr).unwrap();
        waits.since.keys().map(|k| (k.1, k.2.clone())).collect()
    };
    r.certified("sp-a", T1);
    r.submitted_with(
        "sp-b",
        T2,
        r#"{"Claim":{"holder":"dwarf-2","lease_until":1767229200}}"#,
    );
    assert_eq!(
        edges(&none),
        [
            ("CERTIFIED→IN_DELIVERY", "sp-a".to_string()),
            ("SUBMITTED→CERTIFIED", "sp-b".to_string())
        ]
    );
    assert_eq!(
        edges(&by_pr),
        [
            ("SUBMITTED→LANDED", "sp-a".to_string()),
            ("SUBMITTED→LANDED", "sp-b".to_string())
        ]
    );
    let ask = r.req();
    r.s.create_ask("ask-1", Some("sp-b"), None, AT - 500, &ask)
        .unwrap();
    let waits = r.s.waits(&none).unwrap();
    let asked = ("spira".to_string(), "ASK→ANSWERED", "sp-b".to_string());
    assert_eq!(waits.since[&asked], AT - 500);

    let r = Rig::new();
    green_round(&r);
    assert_eq!(r.s.waits(&none).unwrap().rounds["spira"], 1);
    assert_eq!(r.s.wait_moves("spira").unwrap(), Default::default());
    let req = r.req();
    let p = r.s.plan_land("b-1", &fast_forward(4), AT, &req).unwrap();
    r.s.run_planned(p, &req, "land").unwrap();
    let moved = r.s.wait_moves("spira").unwrap();
    assert_eq!((moved.landed, moved.round_closed), (AT, AT), "{moved:?}");
    assert!(r.s.waits(&none).unwrap().rounds.is_empty());
}
