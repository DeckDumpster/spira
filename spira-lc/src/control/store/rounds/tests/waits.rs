use super::*;

#[test_id(tz4n7ce)]
#[test]
fn each_waiting_item_is_on_its_repositorys_edge_and_a_closed_round_or_a_landing_moves_the_wait() {
    let r = Rig::new();
    let none = std::collections::BTreeSet::new();
    let by_pr: std::collections::BTreeSet<String> = ["spira".to_string()].into();
    let edges = |pr| -> Vec<(&str, String)> {
        let waits = r.s.waits(pr, &|_| false).unwrap();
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
    let waits = r.s.waits(&none, &|_| false).unwrap();
    let asked = ("spira".to_string(), "ASK→ANSWERED", "sp-b".to_string());
    assert_eq!(waits.since[&asked], AT - 500);

    let r = Rig::new();
    green_round(&r);
    assert_eq!(r.s.waits(&none, &|_| false).unwrap().rounds["spira"], 1);
    assert_eq!(r.s.wait_moves("spira").unwrap(), Default::default());
    let req = r.req();
    let p = r.s.plan_land("b-1", &fast_forward(4), AT, &req).unwrap();
    r.s.run_planned(p, &req, "land").unwrap();
    let moved = r.s.wait_moves("spira").unwrap();
    assert_eq!((moved.landed, moved.round_closed), (AT, AT), "{moved:?}");
    assert!(r.s.waits(&none, &|_| false).unwrap().rounds.is_empty());
}

#[test_id(tkrvazn)]
#[test]
fn a_gate_that_gave_way_is_told_with_its_round_until_it_starts_again_or_the_tip_moves() {
    let r = Rig::new();
    green_round(&r);
    r.submitted_with(
        "sp-g",
        T2,
        r#"{"Claim":{"holder":"dwarf-2","lease_until":1767229200}}"#,
    );
    let none = std::collections::BTreeSet::new();
    let told = |held: bool| {
        let waits = r.s.waits(&none, &|_| held).unwrap();
        let key = ("spira".to_string(), "sp-g".to_string());
        waits
            .gave_way
            .get(&key)
            .map(|g| (g.round.clone(), g.excusing))
    };
    let gate_wait = |args: &[&str]| {
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let request = format!("t/{}", r.req().id);
        crate::control::gate_wait::run(&r.s, &args, &request, "worker-git").0
    };
    let gave_way = |tip: &str| {
        assert_eq!(
            gate_wait(&["gate-wait", "gave-way", "sp-g", tip, "spira"]),
            0
        );
    };
    assert_eq!(told(true), None);
    gave_way(T2);
    assert_eq!(told(true), Some(("b-1".to_string(), 1)));
    assert_eq!(told(false), Some(("b-1".to_string(), 0)));
    assert_eq!(gate_wait(&["gate-wait", "started", "sp-g"]), 0);
    assert_eq!(told(true), None);
    gave_way(T2);
    assert_eq!(told(true), Some(("b-1".to_string(), 2)));
    gave_way(T1);
    assert_eq!(
        told(true),
        None,
        "the record is of another tip than the row's"
    );

    let args: Vec<String> = ["gate-wait", "gave-way", "sp-g", T2, "spira"]
        .map(String::from)
        .to_vec();
    let (code, _) = crate::control::gate_wait::run(&r.s, &args, "t/other", "dwarf/work");
    assert_eq!(code, crate::REFUSED);
    assert_eq!(told(true), None);
}
