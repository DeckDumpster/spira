use super::*;
use landing_pass::model::GateOutcome;

fn read(rc: i32, out: &str) -> GateRun {
    classify(rc, out.to_string())
}

#[test_id(tfigiqt)]
#[test]
fn the_gates_own_statuses_keep_their_meaning() {
    assert_eq!(read(0, "gate: VERDICT=PASS").outcome, GateOutcome::Pass);
    assert_eq!(
        read(1, "gate: VERDICT=FAIL reason=suite suite=test-x.sh").outcome,
        GateOutcome::Fail
    );
    assert_eq!(
        read(75, "gate: VERDICT=NO_VERDICT reason=lock").outcome,
        GateOutcome::NoVerdict
    );
    let b = read(
        76,
        "gate: VERDICT=BASE_FAIL reason=base-red suite=test-y.sh",
    );
    assert_eq!(
        (b.outcome, b.suite.as_str()),
        (GateOutcome::BaseFail, "test-y.sh")
    );
}

#[test_id(tn4nfkj)]
#[test]
fn a_gate_that_never_ran_is_never_the_branchs_fault() {
    for (rc, why) in [
        (-1, "gate-did-not-start"),
        (127, "gate-not-found"),
        (126, "gate-not-found"),
        (137, "gate-killed"),
        (143, "gate-killed"),
    ] {
        let r = read(rc, "");
        assert!(
            !r.outcome.blames_branch(),
            "status {rc} must not blame the branch"
        );
        assert_eq!(
            (r.outcome, r.reason.as_deref()),
            (GateOutcome::NoVerdict, Some(why))
        );
    }
}
