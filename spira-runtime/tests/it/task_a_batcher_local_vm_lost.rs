//! sp-e30jhh: a round whose round VM is lost under its certify (`round-vm run: INCOMPLETE
//! reason=vm-lost`, `queue round certify` exit 75) is certified again on the same head with a
//! new VM, so the suites the lost pass finished resume. It is not judged red, abandoned or left
//! for attribution, which only an abandon and a re-cut (a new tree, no resume) got out of.

use runtime::units::{Exit, RanOutput, UnitHandle, UnitRan};
use spira_runtime::tasks::a::batcher_local::*;
use spira_runtime::tasks::a::kit::Act;

const NOW: u64 = 1_793_000_000_000;

/// The repo `spira` certifying round `r9` at head `h9`, its certify leg `leg`.
fn certifying(leg: &str) -> Carry {
    let rc = RepoCarry {
        state: State::Certifying,
        round_key: Some("k".into()),
        batch: Some("r9".into()),
        members: vec![("sp-a".into(), "t1".into()), ("sp-b".into(), "t2".into())],
        wt: "w".into(),
        base: "b1".into(),
        leg: Some(leg.into()),
        leg_at_ms: NOW,
        run: 1,
        ..RepoCarry::default()
    };
    Carry {
        repos: [("spira".to_string(), rc)].into(),
    }
}

/// The carried certify leg ended with exit 75, as `queue round certify` ends a pass whose VM died.
fn vm_lost(carry: &Carry) -> (Carry, Vec<Act>) {
    let leg = carry.repos["spira"].leg.clone().expect("a carried leg");
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &leg).unwrap(),
        exit: Exit::Code(75),
        duration_ms: 1,
    };
    on_ran_with(carry, &ran, &RanOutput::captured(b"", b"queue round certify: certify rc=75: INCOMPLETE reason=vm-lost: the round VM died under the pass\n"), NOW).expect("the carried leg's end moves the machine")
}

fn names(acts: &[Act]) -> Vec<&str> {
    acts.iter().map(|a| a.effect.as_str()).collect()
}

#[test_id(thy7mx2)]
#[test]
fn a_round_whose_vm_is_lost_is_certified_again_on_the_same_head_never_abandoned() {
    let first = certifying("spira.r9.certify.1");
    let (again, acts) = vm_lost(&first);
    assert_eq!(
        names(&acts),
        [CERTIFY],
        "a lost VM re-certifies, it does not judge: {acts:?}"
    );
    let leg: Leg = serde_json::from_str(&acts[0].input).unwrap();
    assert_eq!(
        (leg.batch.as_str(), leg.members.len(), leg.wt.as_str()),
        ("r9", 2, "w"),
        "the same round, members and worktree (so the same head and tree)"
    );
    let rc = &again.repos["spira"];
    assert_eq!(rc.state, State::Certifying);
    assert_ne!(
        rc.leg.as_deref(),
        first.repos["spira"].leg.as_deref(),
        "a new certify leg, so a new VM"
    );

    // Lost again: once more on the same head.
    let (twice, acts) = vm_lost(&again);
    assert_eq!(names(&acts), [CERTIFY], "{acts:?}");

    // Past the budget the loss is the host's: no member is charged and the round stays open.
    let (spent, acts) = vm_lost(&twice);
    assert!(
        !names(&acts).contains(&ABANDON)
            && !names(&acts).contains(&EJECT)
            && !names(&acts).contains(&CERTIFY),
        "{acts:?}"
    );
    let rc = spent.repos.get("spira").cloned().unwrap_or_default();
    assert_eq!(
        (rc.state, rc.batch, rc.pace.infra),
        (State::Idle, None, 1),
        "an Infra fault, not a red"
    );
}

fn no_output(carry: &Carry) -> (Carry, Vec<Act>) {
    let leg = carry.repos["spira"].leg.clone().expect("a carried leg");
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &leg).unwrap(),
        exit: Exit::Code(77),
        duration_ms: 1,
    };
    on_ran_with(carry, &ran, &RanOutput::captured(b"fault=vm-no-output\n", b"queue round certify: certify rc=77: INCOMPLETE reason=vm-no-output: VM produced no output\n"), NOW).expect("the carried leg's end moves the machine")
}

#[test_id(tmh9lq0)]
#[test]
fn a_round_whose_vm_produced_no_output_is_certified_once_more_and_a_second_parks_it_open() {
    let (again, acts) = no_output(&certifying("spira.r9.certify.1"));
    assert_eq!(
        names(&acts),
        [CERTIFY],
        "a VM that never started the round re-certifies on a fresh VM: {acts:?}"
    );
    assert_ne!(
        again.repos["spira"].leg.as_deref(),
        Some("spira.r9.certify.1")
    );

    let (parked, acts) = no_output(&again);
    assert!(
        !names(&acts).contains(&ABANDON)
            && !names(&acts).contains(&EJECT)
            && !names(&acts).contains(&CERTIFY),
        "{acts:?}"
    );
    let rc = parked.repos.get("spira").cloned().unwrap_or_default();
    assert_eq!(
        (rc.state, rc.batch, rc.pace.infra),
        (State::Idle, None, 1),
        "an Infra fault, not a red"
    );
}

fn slot_held(carry: &Carry) -> (Carry, Vec<Act>) {
    let leg = carry.repos["spira"].leg.clone().expect("a carried leg");
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &leg).unwrap(),
        exit: Exit::Code(queue::ops::round::HOST_SLOT_HELD),
        duration_ms: 1,
    };
    on_ran_with(
        carry,
        &ran,
        &RanOutput::captured(
            b"fault=host-slot-held\nhost-slot-holder=pid 2470170\n",
            b"queue round certify: certify rc=78: INCOMPLETE\n",
        ),
        NOW,
    )
    .expect("the carried leg's end moves the machine")
}

#[test_id(tz1bk52)]
#[test]
fn a_round_that_never_got_the_host_slot_is_certified_again_then_one_note_names_the_holder() {
    let mut carry = certifying("spira.r9.certify.1");
    carry.repos.get_mut("spira").unwrap().head = "h9".into();
    for n in 0..HOST_SLOT_HELD_RECERTIFIES {
        let (again, acts) = slot_held(&carry);
        assert_eq!(
            names(&acts),
            [CERTIFY],
            "recertify {n} on the same round: {acts:?}"
        );
        assert_eq!(again.repos["spira"].state, State::Certifying);
        assert_eq!(again.repos["spira"].head, "h9");
        carry = again;
    }
    let (spent, acts) = slot_held(&carry);
    assert_eq!(
        names(&acts).iter().filter(|e| **e == PAUSE_ASK).count(),
        1,
        "exactly one operator note: {acts:?}"
    );
    assert!(
        !names(&acts)
            .iter()
            .any(|e| [CERTIFY, ABANDON, EJECT, PAUSE].contains(e)),
        "no further certify, no charge, no pause: {acts:?}"
    );
    let note = &acts.iter().find(|a| a.effect == PAUSE_ASK).unwrap().input;
    for want in [
        "r9",
        "h9",
        "pid 2470170",
        "## Question",
        "## Default",
        "## Class basis",
        "## What was read",
    ] {
        assert!(note.contains(want), "{want}: {note}");
    }
    let rc = spent.repos.get("spira").cloned().unwrap_or_default();
    assert_eq!(
        (rc.state, rc.batch, rc.pace.infra),
        (State::Idle, None, 1),
        "Done with pace Infra"
    );
}

#[test_id(t8h6kvj)]
#[test]
fn a_certify_refused_because_another_certify_runs_is_held_not_judged_or_paused() {
    let carry = certifying("spira.r9.certify.1");
    let leg = carry.repos["spira"].leg.clone().unwrap();
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &leg).unwrap(),
        exit: Exit::Code(queue::ops::round::CERTIFY_BUSY),
        duration_ms: 1,
    };
    let (held, acts) = on_ran_with(&carry, &ran, &RanOutput::captured(b"", b"queue round certify: round r9 is already being certified (pid=7) \xe2\x80\x94 refused\n"), NOW).unwrap();
    assert!(
        acts.iter()
            .all(|a| ![CERTIFY, ABANDON, EJECT, PAUSE, PAUSE_ASK].contains(&a.effect.as_str())),
        "{acts:?}"
    );
    let rc = &held.repos["spira"];
    assert_eq!((rc.state, rc.certify_held), (State::Certifying, true));
    assert_eq!(rc.pace.infra, 0);
}

#[test_id(tvw47t7)]
#[test]
fn the_host_slot_exit_and_holder_file_are_one_contract_across_round_vm_and_queue() {
    assert_eq!(
        round_vm::run::HOST_SLOT_HELD_EXIT,
        queue::ops::round::HOST_SLOT_HELD
    );
    assert!(queue::ops::round::HOST_SLOT_HOLDER_FILE == round_vm::vm_fault::HOST_SLOT_HOLDER_FILE);
}
