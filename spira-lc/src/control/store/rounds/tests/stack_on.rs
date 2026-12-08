use super::*;

/// `id` claimed, adopting a stack on `prereq` at `prereq_tip`, submitted at `tip` and certified.
fn certified_adopter(r: &Rig, id: &str, tip: &str, prereq: &str, prereq_tip: &str) {
    r.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
    let version = |r: &Rig| {
        r.s.record(id)
            .unwrap()
            .unwrap()
            .value
            .row
            .version
            .to_string()
    };
    let send = |r: &Rig, expect: &str, kind: String| r.bead_event(id, expect, &version(r), &kind);
    send(
        r,
        "READY",
        r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#.into(),
    );
    let stack_on = format!(
        r#"{{"StackOn":{{"stack":{{"{prereq}":"{prereq_tip}"}},"stack_depth":1,"stack_max_depth":4}}}}"#
    );
    send(r, "WORKING", stack_on);
    send(r, "WORKING", format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#));
    send(
        r,
        "SUBMITTED",
        format!(r#"{{"GatePass":{{"tip":"{tip}","gate_key":"k1"}}}}"#),
    );
}

#[test_id(tq4sc41)]
#[test]
fn a_round_taking_the_adopter_and_its_sibling_lists_the_sibling_first_and_lands_both() {
    let r = Rig::new();
    r.certified("sp-a", T1);
    certified_adopter(&r, "sp-b", T2, "sp-a", T1);
    let members = two();
    let p = r.s.plan_cut(&r.cut_spec(&members)).unwrap();
    r.s.run_planned(p, &r.req(), "cut").unwrap();
    let (_, round) = r.s.batch("b-1").unwrap().unwrap();
    let order: Vec<&str> = round
        .value
        .members
        .iter()
        .map(|m| m.bead_id.as_str())
        .collect();
    assert_eq!(order, ["sp-a", "sp-b"]);
    batch_event(
        &r,
        BatchState::Open,
        2,
        BatchEventKind::CiStarted { run: "r1".into() },
    );
    batch_event(&r, BatchState::CiRunning, 3, BatchEventKind::Green);
    let p =
        r.s.plan_land("b-1", &fast_forward(4), AT, &r.req())
            .unwrap();
    r.s.run_planned(p, &r.req(), "land").unwrap();
    assert_eq!(
        (r.state("sp-a"), r.state("sp-b")),
        (BeadState::Landed, BeadState::Landed)
    );
}

#[test_id(t46zx65)]
#[test]
fn ejecting_the_sibling_ejects_the_item_that_adopted_a_stack_on_it() {
    let r = Rig::new();
    r.certified("sp-a", T1);
    certified_adopter(&r, "sp-b", T2, "sp-a", T1);
    let p = r.s.plan_cut(&r.cut_spec(&two())).unwrap();
    r.s.run_planned(p, &r.req(), "cut").unwrap();
    let (code, out) = super::eject::eject_prerequisite(&r);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        r.state("sp-b"),
        BeadState::Rework,
        "the adopter followed its sibling out of the round"
    );
    assert_eq!(
        r.s.delivery("sp-b").unwrap().unwrap().value.state,
        DeliveryState::Exited
    );
}
