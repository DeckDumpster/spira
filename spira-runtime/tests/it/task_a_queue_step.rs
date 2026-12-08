//! Acceptance T1–T6 for `queue.step`, instantiated from its contract
//! (`wiki/projects/spira/designs/tasks/queue-step.md`, Acceptance) on `TaskRig`. T4 checks the 16
//! effects; the contract's "18 names" counts `cut_wanted` and `publish_wanted`, which its own table
//! makes Emits with no runner. T6 runs two virtual days (the contract asks seven, over a local and
//! a forge repo).

use std::collections::BTreeMap;

use runtime::event::EventKind;

spira_runtime::family_a_acceptance! {
    module: queue_step,
    registration: QueueStep::new(BTreeMap::new()).registration(),
    tick: EventKind::new(TICK, ""),
    test_ids: [ #[test_id(tw894ky)] #[test_id(tsmocu4)] #[test_id(t0teobg)] #[test_id(t1fqr6r)] #[test_id(tepm8q0)] ],
}

fn local() -> Repo {
    Repo {
        mode: "queue.local".into(),
        lc_ok: true,
        base_sha: "b1".into(),
        ..Repo::default()
    }
}

fn batch() -> OpenBatch {
    OpenBatch {
        id: "batch-7".into(),
        version: 3,
        pr: Some(88),
        branch: "spira/batch-7".into(),
        sealed_head: "h7".into(),
        members: vec!["sp-a".into()],
        batcher_owned: true,
        owner: "batcher".into(),
        flip: Flip::No,
        judged: false,
        fail: String::new(),
    }
}

fn with(repo: Repo) -> Snapshot {
    Snapshot {
        repos: [("spira".to_string(), repo)].into(),
        world_running: true,
        batches_on_store: true,
    }
}

/// The contract's idle fixture: one `queue.local` repo, no batch, no publish record, check unchanged.
fn idle() -> Snapshot {
    with(local())
}

/// An open batch whose check is green at the sealed head, base unmoved.
fn busy() -> Snapshot {
    with(Repo {
        open_batch: Some(batch()),
        pr_state: PrState::Open,
        check: Check::Green,
        sealed_base: Some("b1".into()),
        ..local()
    })
}

use spira_runtime::tasks::a::queue_step as real;

fn no_topics(r: (Carry, Vec<Act>)) -> (Carry, Vec<Act>) {
    (
        r.0,
        r.1.into_iter().filter(|a| a.effect != PR_TOPIC).collect(),
    )
}

fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    no_topics(real::decide(carry, snap))
}

fn decide_with(policy: &Policy, carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Vec<Act>) {
    no_topics(real::decide_with(policy, carry, snap, now_ms))
}

fn on_outcome(
    carry: &Carry,
    effect: &str,
    ok: bool,
    body: &str,
    s: &Step,
    now_ms: u64,
) -> (Carry, Vec<Act>) {
    no_topics(real::on_outcome(carry, effect, ok, body, s, now_ms))
}

fn effects(acts: &[Act]) -> Vec<&str> {
    acts.iter().map(|a| a.effect.as_str()).collect()
}

#[test_id(tda4ox0)]
#[test]
fn queue_step_declares_no_flake_effect() {
    assert!(EFFECTS.iter().all(|e| !e.contains("flake")), "{EFFECTS:?}");
}

#[test_id(ts5o087)]
#[test]
fn t3_every_row_of_the_state_table_is_taken() {
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to), "{from:?} × {on:?}");
    }
}

#[test_id(tj5fcuv)]
#[test]
fn t3_landing_x_unit_ran_is_refused_naming_landing() {
    let refused =
        step(State::Landing, Trigger::UnitRan).expect_err("landing × unit.ran is illegal");
    assert!(refused.contains("Landing"), "{refused}");
}

#[test_id(tcvw4q7)]
#[test]
fn t3_the_recorded_carry_is_the_carry_read() {
    let mut r = rig(1, busy());
    again(&mut r, 2);
    kit::assert_unpoisoned(&r, STREAM);
    kit::assert_read_equals_record::<Carry>(&r, STATE, OBSERVE);
}

/// `tests.rs` step cases: green at the sealed head on an unmoved base fast-forwards.
#[test_id(t2exzfd)]
#[test]
fn t5_green_pushes_the_sealed_head() {
    let (carry, acts) = decide(&Carry::default(), &busy());
    assert_eq!(effects(&acts), [PUSH], "{acts:?}");
    assert_eq!(carry.repos["spira"].state, State::Pushing);
}

/// Red on a batcher-owned batch goes to judgement, a unit leg.
#[test_id(tuzo6r4)]
#[test]
fn t5_red_goes_to_judgement() {
    let red = with(Repo {
        check: Check::Red,
        ..busy().repos["spira"].clone()
    });
    let (carry, acts) = decide(&Carry::default(), &red);
    assert!(effects(&acts).contains(&JUDGEMENT), "{acts:?}");
    assert_eq!(carry.repos["spira"].state, State::Judging);
}

/// A leg that fails leaves its batch unsettled, so the next tick observes and drives it again.
#[test_id(t7q30kl)]
#[test]
fn a_failed_judgement_leg_is_driven_again_on_the_next_tick_and_mails_once() {
    use runtime::units::{Exit, UnitHandle, UnitRan};
    let red = with(Repo {
        check: Check::Red,
        ..busy().repos["spira"].clone()
    });
    let mut carry = Carry::default();
    let mut mails = 0;
    for now in [1, 2, 3].map(|tick| tick * CADENCE_MS) {
        let (judging, acts) = decide_with(&Policy::default(), &carry, &red, now);
        assert!(effects(&acts).contains(&JUDGEMENT), "tick {now}: {acts:?}");
        let key = judging.repos["spira"].leg.clone().expect("a leg in flight");
        let ran = UnitRan {
            handle: UnitHandle::of(NAME, &key).unwrap(),
            exit: Exit::Code(1),
            duration_ms: 5,
        };
        let (after, acts) = on_ran(&judging, &ran, now).expect("its own leg");
        mails += acts.iter().filter(|a| a.effect == NOTIFY).count();
        assert_ne!(
            after.repos["spira"].settled.as_deref(),
            Some("batch-7:3"),
            "tick {now}"
        );
        carry = after;
    }
    assert_eq!(mails, 1);
}

fn red() -> Snapshot {
    with(Repo {
        check: Check::Red,
        ..busy().repos["spira"].clone()
    })
}

const T0: u64 = 1_000;

/// The carry after the red batch was judged at `T0` and its verdict leg exited 0.
fn after_a_green_verdict_leg() -> Carry {
    use runtime::units::{Exit, UnitHandle, UnitRan};
    let (judging, _) = decide_with(&Policy::default(), &Carry::default(), &red(), T0);
    let key = judging.repos["spira"].leg.clone().expect("a leg in flight");
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &key).unwrap(),
        exit: Exit::Code(0),
        duration_ms: 5,
    };
    on_ran(&judging, &ran, T0 + 5).expect("its own leg").0
}

fn judges_at(carry: &Carry, now: u64) -> (Carry, bool) {
    let (next, acts) = decide_with(&Policy::default(), carry, &red(), now);
    assert!(acts.is_empty() || effects(&acts) == [JUDGEMENT], "{acts:?}");
    (next, !acts.is_empty())
}

#[test_id(tgyvebu)]
#[test]
fn a_batch_still_red_after_a_green_verdict_leg_is_judged_again() {
    assert!(judges_at(&after_a_green_verdict_leg(), T0 + CADENCE_MS).1);
}

#[test_id(t0bpwr3)]
#[test]
fn a_wake_inside_the_cadence_starts_no_second_verdict_leg() {
    let (carry, early) = judges_at(&after_a_green_verdict_leg(), T0 + 30_000);
    assert!(!early);
    let (carry, just_short) = judges_at(&carry, T0 + CADENCE_MS - 1);
    assert!(!just_short);
    assert!(judges_at(&carry, T0 + CADENCE_MS).1);
}

#[test_id(tskphgc)]
#[test]
fn another_batchs_first_verdict_leg_is_not_delayed() {
    let mut next = red();
    next.repos
        .get_mut("spira")
        .unwrap()
        .open_batch
        .as_mut()
        .unwrap()
        .id = "batch-8".into();
    let (_, acts) = decide_with(
        &Policy::default(),
        &after_a_green_verdict_leg(),
        &next,
        T0 + 30_000,
    );
    assert_eq!(effects(&acts), [JUDGEMENT]);
}

#[test_id(t16h9y7)]
#[test]
fn a_batch_gone_green_after_a_green_verdict_leg_is_pushed() {
    let (_, acts) = decide_with(
        &Policy::default(),
        &after_a_green_verdict_leg(),
        &busy(),
        T0 + 30_000,
    );
    assert_eq!(effects(&acts), [PUSH], "{acts:?}");
}

/// The carry after a harness fault's re-run was asked for and answered.
fn after_a_rerun(ok: bool) -> Carry {
    let fault = with(Repo {
        check: Check::HarnessFault,
        ..busy().repos["spira"].clone()
    });
    let (settling, acts) = decide_with(&Policy::default(), &Carry::default(), &fault, T0);
    assert_eq!(effects(&acts), [RERUN], "{acts:?}");
    let step: Step = serde_json::from_str(&acts[0].input).unwrap();
    let (next, acts) = on_outcome(&settling, RERUN, ok, "{}", &step, T0 + 5);
    assert_eq!(acts, Vec::<Act>::new());
    next
}

#[test_id(tewhqjt)]
#[test]
fn the_green_of_a_harness_fault_rerun_is_pushed() {
    let (_, acts) = decide_with(
        &Policy::default(),
        &after_a_rerun(true),
        &busy(),
        T0 + CADENCE_MS,
    );
    assert_eq!(effects(&acts), [PUSH], "{acts:?}");
}

#[test_id(t4kj7hu)]
#[test]
fn the_red_of_a_harness_fault_rerun_is_judged() {
    let (_, acts) = decide_with(
        &Policy::default(),
        &after_a_rerun(true),
        &red(),
        T0 + CADENCE_MS,
    );
    assert_eq!(effects(&acts), [JUDGEMENT], "{acts:?}");
}

#[test_id(t4unzi4)]
#[test]
fn a_refused_rerun_leaves_the_batch_observed() {
    let (_, acts) = decide_with(
        &Policy::default(),
        &after_a_rerun(false),
        &busy(),
        T0 + CADENCE_MS,
    );
    assert_eq!(effects(&acts), [PUSH], "{acts:?}");
}

/// Built from the probe's JSON, as the carry's reader sees it.
#[test_id(tdmthyy)]
#[test]
fn a_local_batch_whose_record_carries_a_judgement_is_left_alone() {
    let mut json = serde_json::to_value(red()).unwrap();
    json["repos"]["spira"]["open_batch"]["judged"] = true.into();
    let snap: Snapshot = serde_json::from_value(json).unwrap();
    assert_eq!(snap.repos["spira"].mode, "queue.local");
    let (carry, acts) = decide(&Carry::default(), &snap);
    assert_eq!(acts, Vec::<Act>::new());
    assert_eq!(carry.repos.get("spira").and_then(|r| r.batch.clone()), None);
}

#[test_id(tuf75sm)]
#[test]
fn a_landed_batch_is_not_acted_on_again() {
    let (carry, step) = waiting_in(State::Landing);
    let (landed, _) = on_outcome(&carry, LAND, true, "{}", &step, T0);
    assert_eq!(
        decide_with(&Policy::default(), &landed, &busy(), T0 + CADENCE_MS).1,
        Vec::<Act>::new()
    );
}

#[test_id(ti6ckan)]
#[test]
fn a_wake_after_a_failed_verdict_leg_waits_out_the_cadence() {
    use runtime::units::{Exit, UnitHandle, UnitRan};
    let (judging, _) = decide_with(&Policy::default(), &Carry::default(), &red(), T0);
    let key = judging.repos["spira"].leg.clone().expect("a leg in flight");
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, &key).unwrap(),
        exit: Exit::Code(1),
        duration_ms: 5,
    };
    let (failed, _) = on_ran(&judging, &ran, T0 + 5).expect("its own leg");
    let (carry, early) = judges_at(&failed, T0 + 30_000);
    assert!(!early);
    assert!(judges_at(&carry, T0 + CADENCE_MS).1);
}

#[test_id(t8fml7n)]
#[test]
fn a_wake_inside_the_cadence_starts_no_second_flip_verdict_leg() {
    let snap = flipping(Check::Red, PrState::Open, Flip::VerdictPass);
    let (carry, first) = decide_with(&Policy::default(), &Carry::default(), &snap, T0);
    assert_eq!(effects(&first), [RECONCILE]);
    let (carry, early) = decide_with(&Policy::default(), &carry, &snap, T0 + 30_000);
    assert_eq!(early, Vec::<Act>::new());
    assert_eq!(
        effects(&decide_with(&Policy::default(), &carry, &snap, T0 + CADENCE_MS).1),
        [RECONCILE]
    );
}

/// A wake can read the fault before the forge shows the re-run: it must not spend a retry.
#[test_id(tem0np2)]
#[test]
fn a_fault_still_showing_inside_the_cadence_is_not_rerun_or_given_up_on() {
    let fault = with(Repo {
        check: Check::HarnessFault,
        ..busy().repos["spira"].clone()
    });
    for ok in [true, false] {
        let (carry, early) =
            decide_with(&Policy::default(), &after_a_rerun(ok), &fault, T0 + 30_000);
        assert_eq!(early, Vec::<Act>::new(), "ok={ok}");
        assert_eq!(carry.repos["spira"].fault_retries, 1, "ok={ok}");
        let (_, later) = decide_with(&Policy::default(), &carry, &fault, T0 + CADENCE_MS);
        assert_eq!(effects(&later), [RERUN], "ok={ok}");
    }
}

#[test_id(tvmipaj)]
#[test]
fn each_batch_has_its_own_harness_fault_reruns() {
    let policy = Policy { infra_retries: 1 };
    let fault = |b: OpenBatch| {
        with(Repo {
            check: Check::HarnessFault,
            open_batch: Some(b),
            ..busy().repos["spira"].clone()
        })
    };
    let first = fault(batch());
    let (carry, acts) = decide_with(&policy, &Carry::default(), &first, T0);
    assert_eq!(effects(&acts), [RERUN], "{acts:?}");
    let step: Step = serde_json::from_str(&acts[0].input).unwrap();
    let (carry, _) = on_outcome(&carry, RERUN, true, "{}", &step, T0 + 5);
    let (carry, acts) = decide_with(&policy, &carry, &first, T0 + CADENCE_MS);
    assert_eq!(effects(&acts), [NOTIFY], "{acts:?}");
    let step: Step = serde_json::from_str(&acts[0].input).unwrap();
    assert!(step.subject.contains("retries spent"), "{step:?}");
    let (carry, _) = on_outcome(&carry, NOTIFY, true, "{}", &step, T0 + CADENCE_MS + 5);
    let next = fault(OpenBatch {
        id: "batch-8".into(),
        ..batch()
    });
    let (carry, acts) = decide_with(&policy, &carry, &next, T0 + 2 * CADENCE_MS);
    assert_eq!(effects(&acts), [RERUN], "{acts:?}");
    assert_eq!(carry.repos["spira"].fault_retries, 1);
    let step: Step = serde_json::from_str(&acts[0].input).unwrap();
    let (carry, _) = on_outcome(&carry, RERUN, true, "{}", &step, T0 + 2 * CADENCE_MS + 5);
    let resealed = fault(OpenBatch {
        id: "batch-8".into(),
        version: 4,
        ..batch()
    });
    let (carry, acts) = decide_with(&policy, &carry, &resealed, T0 + 3 * CADENCE_MS);
    assert_eq!(
        effects(&acts),
        [RERUN],
        "a re-sealed version is a new batch: {acts:?}"
    );
    assert_eq!(carry.repos["spira"].fault_retries, 1);
}

#[test_id(tdairlr)]
#[test]
fn the_probe_marks_a_local_records_judgement() {
    let record = |extra: &[(&str, &str)]| {
        let fields = [("owner", "batcher"), ("members", "sp-a:t1")]
            .iter()
            .chain(extra)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        store_view::Record {
            id: "batch-7".into(),
            state: "OPEN".into(),
            fields,
        }
    };
    assert!(edge::open_batch_of(record(&[("judgement", "j-1")])).judged);
    assert!(!edge::open_batch_of(record(&[])).judged);
}

#[test_id(thf1sv9)]
#[test]
fn the_judgement_leg_is_the_queues_verdict_pass_for_the_repo() {
    assert_eq!(
        verdict_leg_argv("/r/queue".into(), "dumpstar"),
        ["/r/queue", "verdict", "dumpstar"]
    ); // not a path: an argv word, never opened
}

const NAMED_TEST_RED: &str = "red\nfailed-step: gate / Run tests\nstep-log:         FAIL [   0.412s] (1/1) demo::it a_test\n";

fn flipping(check: Check, pr_state: PrState, flip: Flip) -> Snapshot {
    let batch = OpenBatch { flip, ..batch() };
    with(Repo {
        mode: "queue".into(),
        open_batch: Some(batch),
        pr_state,
        check,
        ..busy().repos["spira"].clone()
    })
}

#[test_id(tr24rm2)]
#[test]
fn a_batch_the_flip_rerun_speaks_for_goes_to_the_verdict_leg_each_tick_neither_pushed_nor_judged() {
    for (check, pr) in [
        (Check::Red, PrState::Open),
        (Check::Green, PrState::Open),
        (Check::None, PrState::Merged),
    ] {
        let snap = flipping(check, pr, Flip::VerdictPass);
        let (carry, first) = decide_with(&Policy::default(), &Carry::default(), &snap, CADENCE_MS);
        let (_, again) = decide_with(&Policy::default(), &carry, &snap, 2 * CADENCE_MS);
        for acts in [&first, &again] {
            assert_eq!(effects(acts), [RECONCILE], "{check:?} {pr:?}");
        }
        assert_ne!(first[0].key, again[0].key, "each tick asks anew: {check:?}");
    }
}

#[test_id(thh4c7d)]
#[test]
fn a_red_the_verdict_leg_already_judged_is_not_judged_again() {
    let (_, acts) = decide(
        &Carry::default(),
        &flipping(Check::Red, PrState::Open, Flip::Judged),
    );
    assert_eq!(acts, Vec::<Act>::new());
}

#[test_id(tusd816)]
#[test]
fn the_flip_speaks_for_a_named_test_red_and_for_the_green_or_merge_that_owes_a_fix_bead() {
    let hold = |rerun, owed, judged, merged, out: &str| {
        flip_hold(
            &FlipRecord {
                rerun,
                owed,
                judged,
            },
            merged,
            out,
        )
    };
    assert_eq!(
        hold(false, false, false, false, NAMED_TEST_RED),
        Flip::VerdictPass
    );
    let excerpt_only = "red\nfailed-step: gate / Run tests\nstep-log: ##[error]exit 1\nfail-evidence: FAILED tests/test_a.py::test_x - boom\n";
    assert_eq!(
        hold(false, false, false, false, excerpt_only),
        Flip::VerdictPass
    );
    assert_eq!(
        hold(true, true, false, false, NAMED_TEST_RED),
        Flip::VerdictPass
    );
    assert_eq!(hold(true, true, false, false, "green\n"), Flip::VerdictPass);
    assert_eq!(hold(true, true, false, true, ""), Flip::VerdictPass);
    assert_eq!(hold(true, false, true, false, NAMED_TEST_RED), Flip::Judged);
    assert_eq!(
        hold(false, false, true, false, NAMED_TEST_RED),
        Flip::Judged
    );
    assert_eq!(hold(true, true, false, false, "pending\n"), Flip::No);
    assert_eq!(hold(true, false, false, false, "green\n"), Flip::No);
    assert_eq!(
        hold(false, false, false, false, "red\nred-suite: test-a.sh\n"),
        Flip::No
    );
}

/// A `batch open` cut short: the record is in the store and no PR was ever recorded on it.
fn opening(owner: &str, on_store: bool) -> Snapshot {
    let batch = OpenBatch {
        pr: None,
        owner: owner.into(),
        batcher_owned: owner == "batcher",
        ..batch()
    };
    let snap = with(Repo {
        mode: "queue".into(),
        open_batch: Some(batch),
        pr_state: PrState::None,
        check: Check::None,
        ..busy().repos["spira"].clone()
    });
    Snapshot {
        batches_on_store: on_store,
        ..snap
    }
}

#[test_id(twj6356)]
#[test]
fn a_batcher_record_with_no_pr_is_swept_on_every_tick_and_never_settled() {
    let snap = opening("batcher", true);
    let (carry, first) = decide(&Carry::default(), &snap);
    assert_eq!(effects(&first), [SWEEP], "{first:?}");
    assert_eq!(carry.repos["spira"].state, State::Waiting);
    assert_ne!(carry.repos["spira"].settled.as_deref(), Some("batch-7:3"));
    let (_, again) = decide(&carry, &snap);
    assert_eq!(effects(&again), [SWEEP], "{again:?}");
}

#[test_id(tt5t01y)]
#[test]
fn the_task_asks_to_sweep_a_record_with_no_pr_two_ticks_running() {
    let mut r = rig(1, opening("batcher", true));
    assert_eq!(inputs(&r, SWEEP).len(), 1, "{:?}", r.requested());
    again(&mut r, 1);
    assert_eq!(inputs(&r, SWEEP).len(), 2, "{:?}", r.requested());
}

#[test_id(t2lgzfa)]
#[test]
fn a_record_with_no_pr_is_not_swept_off_the_store_or_when_the_batcher_does_not_own_it() {
    for (owner, on_store) in [("batcher", false), ("operator", true), ("concierge", true)] {
        let (_, acts) = decide(&Carry::default(), &opening(owner, on_store));
        assert_eq!(acts, Vec::<Act>::new(), "{owner}, on_store={on_store}");
    }
}

/// `classify_fault_rerun`: a harness fault reruns once.
#[test_id(tjp6f18)]
#[test]
fn t5_a_harness_fault_reruns() {
    let fault = with(Repo {
        check: Check::HarnessFault,
        ..busy().repos["spira"].clone()
    });
    let (_, acts) = decide(&Carry::default(), &fault);
    assert!(
        effects(&acts).contains(&RERUN) || effects(&acts).contains(&NOTIFY),
        "{acts:?}"
    );
}

/// `ops/reconcile.rs:22`: a closed or merged PR is reconciled.
#[test_id(t68v4uw)]
#[test]
fn t5_a_closed_pr_is_reconciled() {
    let closed = with(Repo {
        pr_state: PrState::Closed,
        check: Check::None,
        ..busy().repos["spira"].clone()
    });
    let (_, acts) = decide(&Carry::default(), &closed);
    assert!(effects(&acts).contains(&RECONCILE), "{acts:?}");
}

fn operator_batch(owner: &str, pr_state: PrState, check: Check) -> Snapshot {
    let batch = OpenBatch {
        owner: owner.into(),
        batcher_owned: false,
        ..batch()
    };
    with(Repo {
        open_batch: Some(batch),
        pr_state,
        check,
        ..busy().repos["spira"].clone()
    })
}

fn reconcile_keys(acts: &[Act]) -> Vec<&str> {
    acts.iter()
        .filter(|a| a.effect == RECONCILE)
        .map(|a| a.key.as_str())
        .collect()
}

#[test_id(tj2q56i)]
#[test]
fn t5_a_merged_pr_of_an_operator_batch_is_reconciled() {
    let (_, acts) = decide(
        &Carry::default(),
        &operator_batch("operator", PrState::Merged, Check::None),
    );
    assert_eq!(reconcile_keys(&acts), ["batch-7"], "{acts:?}");
}

#[test_id(taztjqz)]
#[test]
fn t5_a_closed_pr_of_an_operator_batch_is_reconciled() {
    let (_, acts) = decide(
        &Carry::default(),
        &operator_batch("operator", PrState::Closed, Check::None),
    );
    assert_eq!(reconcile_keys(&acts), ["batch-7"], "{acts:?}");
}

#[test_id(tzn3uv5)]
#[test]
fn t5_a_merged_pr_of_a_concierge_batch_is_reconciled() {
    let (_, acts) = decide(
        &Carry::default(),
        &operator_batch("concierge", PrState::Merged, Check::None),
    );
    assert_eq!(reconcile_keys(&acts), ["batch-7"], "{acts:?}");
}

#[test_id(tnrxdm3)]
#[test]
fn t5_a_closed_pr_of_a_concierge_batch_is_reconciled() {
    let (_, acts) = decide(
        &Carry::default(),
        &operator_batch("concierge", PrState::Closed, Check::None),
    );
    assert_eq!(reconcile_keys(&acts), ["batch-7"], "{acts:?}");
}

#[test_id(thck4pn)]
#[test]
fn a_merged_concierge_batch_owed_a_flip_gets_the_reconcile_leg() {
    let mut snap = operator_batch("concierge", PrState::Merged, Check::None);
    snap.repos
        .get_mut("spira")
        .unwrap()
        .open_batch
        .as_mut()
        .unwrap()
        .flip = Flip::VerdictPass;
    let (_, acts) = decide(&Carry::default(), &snap);
    assert_eq!(effects(&acts), [RECONCILE], "{acts:?}");
}

/// Runs `read_forge` with a recording forge: pr-state answers `pr`, check-status answers `status`.
fn forge_reads(
    pr: &str,
    status: &str,
    flip: FlipRecord,
    rc: Option<&RepoCarry>,
) -> (Vec<String>, PrState, Check) {
    let seen = std::cell::RefCell::new(vec![]);
    let forge = |verb: &str, _: &[&str]| -> Result<String, String> {
        seen.borrow_mut().push(verb.to_string());
        Ok(if verb == "pr-state" { pr } else { status }.to_string())
    };
    let (state, check) = read_forge(&forge, &mut batch(), &flip, "queue", rc).unwrap();
    (seen.into_inner(), state, check)
}

#[test_id(tyipy77)]
#[test]
fn a_merged_pr_with_no_flip_owed_reads_pr_state_only() {
    let (seen, state, _) = forge_reads("MERGED", "green\n", FlipRecord::default(), None);
    assert_eq!(seen, ["pr-state"]);
    assert_eq!(state, PrState::Merged);
}

#[test_id(tm8sr02)]
#[test]
fn a_batch_the_task_saw_end_or_settled_reads_no_forge() {
    for rc in [
        RepoCarry {
            ended: Some("batch-7:3".into()),
            ended_state: PrState::Closed,
            ..RepoCarry::default()
        },
        RepoCarry {
            settled: Some("batch-7:3".into()),
            ..RepoCarry::default()
        },
    ] {
        let (seen, ..) = forge_reads("OPEN", "green\n", FlipRecord::default(), Some(&rc));
        assert_eq!(seen, Vec::<String>::new(), "{rc:?}");
    }
    let (_, state, _) = forge_reads(
        "OPEN",
        "",
        FlipRecord::default(),
        Some(&RepoCarry {
            ended: Some("batch-7:3".into()),
            ended_state: PrState::Closed,
            ..RepoCarry::default()
        }),
    );
    assert_eq!(state, PrState::Closed);
}

#[test_id(tfkier3)]
#[test]
fn a_batch_the_task_ended_on_another_version_is_read_again() {
    let rc = RepoCarry {
        ended: Some("batch-7:2".into()),
        ended_state: PrState::Closed,
        ..RepoCarry::default()
    };
    assert_eq!(
        forge_reads("OPEN", "pending\n", FlipRecord::default(), Some(&rc)).0,
        ["pr-state", "check-status"]
    );
}

#[test_id(tmgwm18)]
#[test]
fn a_merged_pr_with_a_flip_owed_reads_both() {
    let owed = FlipRecord {
        owed: true,
        ..FlipRecord::default()
    };
    assert_eq!(
        forge_reads("MERGED", "green\n", owed, None).0,
        ["pr-state", "check-status"]
    );
    let rerun = FlipRecord {
        rerun: true,
        ..FlipRecord::default()
    };
    assert_eq!(
        forge_reads("CLOSED", "red\n", rerun, None).0,
        ["pr-state", "check-status"]
    );
}

#[test_id(t7sc5tw)]
#[test]
fn an_open_pr_reads_both() {
    assert_eq!(
        forge_reads("OPEN", "pending\n", FlipRecord::default(), None).0,
        ["pr-state", "check-status"]
    );
}

#[test_id(tn8an9k)]
#[test]
fn an_ended_concierge_batch_is_reconciled_once_and_its_next_probe_reads_no_forge() {
    let mut r = rig(1, operator_batch("concierge", PrState::Merged, Check::None));
    assert_eq!(inputs(&r, RECONCILE).len(), 1, "{:?}", r.requested());
    again(&mut r, 1);
    let probe_input = r
        .requested()
        .iter()
        .rev()
        .find(|q| q.name == OBSERVE)
        .map(|q| q.input.clone())
        .expect("the probe was asked again");
    let carry: Carry = serde_json::from_str(&probe_input).unwrap();
    let rc = &carry.repos["spira"];
    assert_eq!(rc.ended.as_deref(), Some("batch-7:3"));
    assert_eq!(
        forge_reads("MERGED", "green\n", FlipRecord::default(), Some(rc)).0,
        Vec::<String>::new()
    );
}

#[test_id(tfqk7xu)]
#[test]
fn t5_an_open_pr_of_an_operator_batch_is_neither_pushed_nor_judged() {
    for (check, base) in [
        (Check::Green, "b1"),
        (Check::Green, "b2"),
        (Check::Red, "b1"),
        (Check::HarnessFault, "b1"),
    ] {
        let mut snap = operator_batch("operator", PrState::Open, check);
        snap.repos.get_mut("spira").unwrap().base_sha = base.into();
        let (carry, acts) = decide(&Carry::default(), &snap);
        assert!(
            acts.iter()
                .all(|a| ![PUSH, JUDGEMENT, SWEEP, RERUN].contains(&a.effect.as_str())),
            "{check:?} on {base}: {acts:?}"
        );
        assert_eq!(
            carry.repos.get("spira").and_then(|r| r.batch.as_deref()),
            None,
            "{check:?} on {base}"
        );
    }
}

fn held_changes(r: &TaskRig) -> Vec<spira_runtime::watch_topics::Change> {
    r.requested()
        .iter()
        .filter(|q| q.name == spira_runtime::watchers::WATCH_PUBLISH)
        .map(|q| serde_json::from_str(&q.input).unwrap())
        .collect()
}

const OWNER_ACTS: [&str; 6] = [PUSH, JUDGEMENT, SWEEP, RERUN, EJECT, RECONCILE];

fn held_rig(owner: &str, check: Check) -> TaskRig {
    let mut r = rig(1, operator_batch(owner, PrState::Open, check));
    again(&mut r, 1);
    kit::assert_unpoisoned(&r, STREAM);
    for effect in OWNER_ACTS {
        assert_eq!(inputs(&r, effect), Vec::<&str>::new(), "{effect}");
    }
    r
}

#[test_id(tiduuic)]
#[test]
fn a_concierge_held_batch_with_an_answered_check_publishes_one_condition_naming_its_way_out() {
    let r = held_rig("concierge", Check::Red);
    let [change] = &held_changes(&r)[..] else {
        panic!("one publish: {:?}", held_changes(&r))
    };
    assert_eq!(
        (
            change.prefix.as_str(),
            change.set.keys().map(String::as_str).collect::<Vec<_>>()
        ),
        ("watch/queue-held", vec!["spira"])
    );
    let line = &change.set["spira"].text;
    assert!(
        [
            "batch-7",
            "#88",
            "concierge",
            "CI red",
            "queue verdict spira as concierge",
            "queue release spira"
        ]
        .iter()
        .all(|w| line.contains(w)),
        "{line}"
    );
}

#[test_id(tb5sfvp)]
#[test]
fn an_operator_held_batch_publishes_the_condition_without_a_release_clause() {
    let r = held_rig("operator", Check::Green);
    let [change] = &held_changes(&r)[..] else {
        panic!("one publish")
    };
    let line = &change.set["spira"].text;
    assert!(
        line.contains("held for operator") && line.contains("queue verdict spira as operator"),
        "{line}"
    );
    assert!(!line.contains("queue release"), "{line}");
}

#[test_id(tkpe0cy)]
#[test]
fn a_held_batch_whose_check_is_pending_raises_no_condition() {
    let r = held_rig("concierge", Check::Pending);
    assert_eq!(held_changes(&r), vec![]);
}

#[test_id(t8hnx3q)]
#[test]
fn a_held_condition_is_cleared_when_its_batch_is_gone_or_its_pr_ended() {
    for after in [
        with(Repo {
            open_batch: None,
            ..busy().repos["spira"].clone()
        }),
        operator_batch("concierge", PrState::Merged, Check::None),
    ] {
        let (carry, _) = decide_with(
            &Policy::default(),
            &Carry::default(),
            &operator_batch("concierge", PrState::Open, Check::Red),
            1_000,
        );
        let (next, acts) = decide_with(&Policy::default(), &carry, &after, 2_000);
        let published: Vec<spira_runtime::watch_topics::Change> = acts
            .iter()
            .filter(|a| a.effect == spira_runtime::watchers::WATCH_PUBLISH)
            .map(|a| serde_json::from_str(&a.input).unwrap())
            .collect();
        let [change] = &published[..] else {
            panic!("one clearing change: {acts:?}")
        };
        assert_eq!(
            (change.set.len(), change.clear.as_slice()),
            (0, &["spira".to_string()][..])
        );
        assert!(next.watch.published.is_empty());
    }
}

#[test_id(tcjd3r2)]
#[test]
fn a_held_batch_is_published_once_while_it_stays_held() {
    let snap = operator_batch("concierge", PrState::Open, Check::Red);
    let (carry, first) = decide_with(&Policy::default(), &Carry::default(), &snap, 1_000);
    let (_, second) = decide_with(&Policy::default(), &carry, &snap, 2_000);
    let count = |acts: &[Act]| {
        acts.iter()
            .filter(|a| a.effect == spira_runtime::watchers::WATCH_PUBLISH)
            .count()
    };
    assert_eq!((count(&first), count(&second)), (1, 0));
}

#[test_id(tpqx6wd)]
#[test]
fn a_held_batch_whose_check_answered_is_read_for_its_pr_state_only() {
    let mut rc = RepoCarry {
        held_check: Some(("batch-7:3".into(), Check::Red)),
        ..RepoCarry::default()
    };
    let seen = std::cell::RefCell::new(vec![]);
    let forge = |verb: &str, _: &[&str]| -> Result<String, String> {
        seen.borrow_mut().push(verb.to_string());
        Ok(if verb == "pr-state" {
            "OPEN"
        } else {
            "green\n"
        }
        .to_string())
    };
    let mut held = OpenBatch {
        owner: "concierge".into(),
        batcher_owned: false,
        ..batch()
    };
    let read = read_forge(
        &forge,
        &mut held,
        &FlipRecord::default(),
        "queue",
        Some(&rc),
    )
    .unwrap();
    assert_eq!(
        (seen.borrow().clone(), read),
        (vec!["pr-state".to_string()], (PrState::Open, Check::Red))
    );
    rc.held_check = Some(("batch-7:2".into(), Check::Red));
    seen.borrow_mut().clear();
    read_forge(
        &forge,
        &mut held,
        &FlipRecord::default(),
        "queue",
        Some(&rc),
    )
    .unwrap();
    assert_eq!(
        *seen.borrow(),
        ["pr-state", "check-status"],
        "another version of the batch is read afresh"
    );
}

#[test_id(t1d4az2)]
#[test]
fn the_carry_a_held_batch_leaves_makes_its_next_probe_skip_check_status() {
    let (carry, _) = decide_with(
        &Policy::default(),
        &Carry::default(),
        &operator_batch("concierge", PrState::Open, Check::Red),
        1_000,
    );
    let rc = &carry.repos["spira"];
    assert_eq!(rc.held_check, Some(("batch-7:3".to_string(), Check::Red)));
    let pending = decide_with(
        &Policy::default(),
        &Carry::default(),
        &operator_batch("concierge", PrState::Open, Check::Pending),
        1_000,
    )
    .0;
    assert!(
        pending
            .repos
            .get("spira")
            .is_none_or(|rc| rc.held_check.is_none()),
        "a pending check is read again"
    );
}

#[test_id(txo9m9u)]
#[test]
fn a_held_batch_whose_pr_merged_is_still_read_as_an_ended_one() {
    let rc = RepoCarry {
        held_check: Some(("batch-7:3".into(), Check::Red)),
        ..RepoCarry::default()
    };
    let (seen, state, _) = forge_reads(
        "MERGED",
        "green\n",
        FlipRecord {
            owed: true,
            ..FlipRecord::default()
        },
        Some(&rc),
    );
    assert_eq!(
        (seen, state),
        (
            vec!["pr-state".to_string(), "check-status".to_string()],
            PrState::Merged
        )
    );
}

#[test_id(tg1u94e)]
#[test]
fn a_held_line_is_said_again_when_the_owner_changes_under_the_same_batch() {
    let (carry, _) = decide_with(
        &Policy::default(),
        &Carry::default(),
        &operator_batch("concierge", PrState::Open, Check::Red),
        1_000,
    );
    let (next, acts) = decide_with(
        &Policy::default(),
        &carry,
        &operator_batch("operator", PrState::Open, Check::Red),
        2_000,
    );
    assert_eq!(
        acts.iter()
            .filter(|a| a.effect == spira_runtime::watchers::WATCH_PUBLISH)
            .count(),
        1,
        "{acts:?}"
    );
    assert!(!next.watch.published["spira"].text.contains("queue release"));
}

/// The contract's States table sends `Observing × no batch, no publish rec` to `Cutting` with a
/// `cut_wanted` Emit, while its T2 makes that same snapshot silent. Silence wins (the soak
/// lesson): the idle repo settles once and then asks for nothing, so a cut is wanted only on a change.
#[test_id(t2fsscz)]
#[test]
fn t5_an_idle_repo_settles_once_then_wants_nothing() {
    let (carry, _) = decide(&Carry::default(), &idle());
    assert_eq!(decide(&carry, &idle()).1, Vec::<Act>::new());
}

/// The forge's view of an open batch is the batch record's: a pending check writes no
/// `forge-state` file, on the first pass or the next.
#[test_id(tk6dalr)]
#[test]
fn t5_a_pending_check_records_no_forge_state_file() {
    let pending = with(Repo {
        check: Check::Pending,
        ..busy().repos["spira"].clone()
    });
    let (carry, first) = decide(&Carry::default(), &pending);
    assert!(
        first.iter().all(
            |a| !(a.effect == RECORD && a.input.contains(queue::ops::forge_batch::FORGE_STATE))
        ),
        "{first:?}"
    );
    let (_, again) = decide(&carry, &pending);
    assert!(!effects(&again).contains(&RECORD), "{again:?}");
}

/// The judgement leg's `unit.ran`, on this task's own stream, moves the judging repo at once: a
/// green one is recorded and wants the cut on the base it was judged on; another task's run, or
/// a leg this repo is not judging, changes nothing.
#[test_id(tb2h82a)]
#[test]
fn t3_the_judgement_unit_ran_moves_the_machine_at_once() {
    use runtime::units::{Exit, UnitHandle, UnitRan};
    let rc = RepoCarry {
        state: State::Judging,
        leg: Some("spira.j1".into()),
        base: "b2".into(),
        mode: "queue.local".into(),
        batch: Some("b-1:3".into()),
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("spira".to_string(), rc)].into(),
        ..Carry::default()
    };
    let ran = |task: &str, key: &str, exit| UnitRan {
        handle: UnitHandle::of(task, key).unwrap(),
        exit,
        duration_ms: 5,
    };
    let (next, acts) =
        on_ran(&carry, &ran(NAME, "spira.j1", Exit::Code(0)), 1).expect("its own leg");
    let names: Vec<&str> = acts.iter().map(|a| a.effect.as_str()).collect();
    assert!(
        names.contains(&RECORD) && names.contains(&CUT_WANTED) && names.contains(&PUBLISH_WANTED),
        "{names:?}"
    );
    assert!(
        acts.iter()
            .any(|a| a.effect == PUBLISH_WANTED && a.key.ends_with("/b2")),
        "the cut is on the judged base: {acts:?}"
    );
    assert_ne!(
        next.repos.get("spira").map(|r| r.state),
        Some(State::Judging)
    );
    let (_, acts) = on_ran(&carry, &ran(NAME, "spira.j1", Exit::Code(1)), 1).expect("its own leg");
    assert!(
        acts.iter().any(|a| a.effect == NOTIFY),
        "a failed judgement notifies: {acts:?}"
    );
    assert!(
        on_ran(&carry, &ran("batcher.local", "spira.j1", Exit::Code(0)), 1).is_none(),
        "another task's run"
    );
    assert!(
        on_ran(&carry, &ran(NAME, "spira.other", Exit::Code(0)), 1).is_none(),
        "a leg not being judged"
    );
}

#[test_id(t6arui9)]
#[test]
fn the_carry_stays_under_the_journal_column_for_the_longest_repo_names_and_the_rest_wait() {
    let one = busy().repos["spira"].clone();
    let name = |i: usize| format!("{i:04}-{}", "r".repeat(250));
    let snap = Snapshot {
        repos: (0..600).map(|i| (name(i), one.clone())).collect(),
        world_running: true,
        ..Snapshot::default()
    };
    let (carry, _) = decide(&Carry::default(), &snap);
    let bytes = serde_json::to_string(&carry).unwrap().len();
    assert!(
        bytes < 65_535 && !carry.repos.is_empty() && carry.repos.len() < 600,
        "{} repos, {bytes} bytes",
        carry.repos.len()
    );
    let (again, _) = decide(&carry, &snap);
    assert!(
        carry.repos.keys().all(|k| again.repos.contains_key(k)),
        "a carried repo keeps its entry"
    );
    assert!(serde_json::to_string(&again).unwrap().len() < 65_535);
}

fn at_work() -> TaskRig {
    let mut r = rig(1, busy());
    r.advance(CADENCE_MS).unwrap();
    r
}

#[test_id(tbwtwol)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    kit::assert_kept_as_rows(&at_work(), NAME);
}

#[test_id(t4r5kwh)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(
        at_work,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

/// The judgement leg ended while the runtime was down, so its `unit.ran` was never heard: the
/// next tick reads the unit through `unit.facts` and the machine moves on what it says.
#[test_id(tvxbbky)]
#[test]
fn t3_a_judgement_whose_unit_ran_was_lost_is_read_through_unit_facts() {
    use runtime::units::{Exit, UnitFacts, UnitState, UNIT_FACTS};
    let rc = RepoCarry {
        state: State::Judging,
        leg: Some("spira.j1".into()),
        base: "b2".into(),
        mode: "queue.local".into(),
        batch: Some("b-1:3".into()),
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("spira".to_string(), rc)].into(),
        ..Carry::default()
    };
    let facts = serde_json::to_string(&UnitFacts {
        state: UnitState::Inactive,
        main_pid: None,
        exit: Some(Exit::Code(0)),
        since_ms: Some(1),
    })
    .unwrap();
    let mut r = TaskRig::new(1, QueueStep::new(BTreeMap::new()).registration())
        .unwrap()
        .double(UNIT_FACTS, move |_| Ok(facts.clone()));
    r.tick(
        STREAM,
        EventKind::new(STATE, &serde_json::to_string(&carry).unwrap()),
    )
    .unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    let asked: Vec<&str> = r.requested().iter().map(|q| q.name.as_str()).collect();
    assert!(
        asked.contains(&UNIT_FACTS),
        "the tick reads the in-flight leg: {asked:?}"
    );
    assert!(
        asked.contains(&RECORD),
        "the exit read from facts judged the leg: {asked:?}"
    );
}

fn green_publish() -> Repo {
    Repo {
        publish_rec: Some(PublishRec {
            pr: 1123,
            head: "f89d".into(),
            branch: "spira/publish/1".into(),
        }),
        publish_check: Check::Green,
        ..local()
    }
}

fn wakes(snap: Snapshot) -> usize {
    let (_, acts) = decide_with(&Policy::default(), &Carry::default(), &snap, 5);
    acts.iter().filter(|a| a.effect == PUBLISH_WANTED).count()
}

#[test_id(tn8vn5p)]
#[test]
fn a_green_standing_publish_record_wakes_publish_once() {
    assert_eq!(wakes(with(green_publish())), 1);
}

#[test_id(ttf2qfg)]
#[test]
fn a_publish_record_still_being_checked_wakes_nothing() {
    for check in [Check::Pending, Check::None] {
        assert_eq!(
            wakes(with(Repo {
                publish_check: check,
                ..green_publish()
            })),
            0,
            "{check:?}"
        );
    }
}

#[test_id(t2hlnr5)]
#[test]
fn a_red_or_untested_publish_check_wakes_publish_once_and_again_after_a_rerun() {
    let seen = |carry: &Carry, check: Check| {
        let (next, acts) = decide_with(
            &Policy::default(),
            carry,
            &with(Repo {
                publish_check: check,
                ..green_publish()
            }),
            5,
        );
        (
            next,
            acts.iter().filter(|a| a.effect == PUBLISH_WANTED).count(),
        )
    };
    for check in [Check::Red, Check::HarnessFault] {
        let (told, first) = seen(&Carry::default(), check);
        let (still, again) = seen(&told, check);
        let (rerunning, _) = seen(&still, Check::Pending);
        assert_eq!(
            (first, again, seen(&rerunning, check).1),
            (1, 0, 1),
            "{check:?}"
        );
    }
}

#[test_id(tuak86d)]
#[test]
fn no_publish_record_a_queue_mode_repo_or_a_dead_lc_wakes_nothing() {
    assert_eq!(
        wakes(with(Repo {
            publish_rec: None,
            ..green_publish()
        })),
        0
    );
    assert_eq!(
        wakes(with(Repo {
            mode: "queue".into(),
            ..green_publish()
        })),
        0
    );
    assert_eq!(
        wakes(with(Repo {
            lc_ok: false,
            ..green_publish()
        })),
        0
    );
}

#[test_id(tkjg7qf)]
#[test]
fn a_repo_judging_a_batch_still_wakes_publish_on_a_green_record() {
    let rc = RepoCarry {
        state: State::Judging,
        leg: Some("spira.j1".into()),
        base: "b2".into(),
        mode: "queue.local".into(),
        batch: Some("b-1:3".into()),
        leg_at_ms: 5,
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("spira".to_string(), rc)].into(),
        ..Carry::default()
    };
    let (_, acts) = decide_with(&Policy::default(), &carry, &with(green_publish()), 5);
    assert_eq!(
        acts.iter().filter(|a| a.effect == PUBLISH_WANTED).count(),
        1
    );
}

/// The rig with `hung` in flight at a restart, then reopened and settled.
fn restarted_with(hung: &str, snap: Snapshot) -> TaskRig {
    let snap = serde_json::to_string(&snap).unwrap();
    let mut r = TaskRig::new(1, QueueStep::new(BTreeMap::new()).registration())
        .unwrap()
        .hanging(hung)
        .double(OBSERVE, move |_| Ok(snap.clone()));
    for e in EFFECTS.iter().filter(|e| **e != OBSERVE) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert_eq!(
        inputs(&r, hung).len(),
        1,
        "{hung} is in flight at the restart: {:?}",
        r.requested()
    );
    r.reopen(QueueStep::new(BTreeMap::new()).registration())
        .unwrap();
    r.run_until_idle().unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    r
}

fn inputs<'a>(r: &'a TaskRig, effect: &str) -> Vec<&'a str> {
    r.requested()
        .iter()
        .filter(|q| q.name == effect)
        .map(|q| q.input.as_str())
        .collect()
}

fn asked_again_and_nothing_refused(effect: &str) {
    let r = restarted_with(effect, busy());
    let asked = inputs(&r, effect);
    assert!(
        matches!(asked[..], [a, b] if a == b),
        "{effect} is asked twice with one input: {asked:?}"
    );
    assert_eq!(inputs(&r, NOTIFY), Vec::<&str>::new());
}

#[test_id(twfoj1n)]
#[test]
fn a_push_lost_at_a_restart_is_asked_again_and_no_refusal_is_told() {
    asked_again_and_nothing_refused(PUSH);
}

#[test_id(tbzpcbz)]
#[test]
fn a_land_lost_at_a_restart_is_asked_again_and_no_refusal_is_told() {
    asked_again_and_nothing_refused(LAND);
}

#[test_id(t0dv7p3)]
#[test]
fn a_judgement_lost_at_a_restart_stays_judging_and_tells_no_refusal() {
    let red = with(Repo {
        check: Check::Red,
        ..busy().repos["spira"].clone()
    });
    let r = restarted_with(JUDGEMENT, red);
    assert_eq!(inputs(&r, NOTIFY), Vec::<&str>::new());
    let carry: Carry = r
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .expect("a recorded carry");
    assert_eq!(carry.repos["spira"].state, State::Judging);
}

/// The carry and act input of a repo whose `state` waits on an effect for batch-7.
fn waiting_in(state: State) -> (Carry, Step) {
    let rc = RepoCarry {
        state,
        batch: Some("batch-7:3".into()),
        leg: Some("spira.j1".into()),
        ..RepoCarry::default()
    };
    let step = Step {
        repo: "spira".into(),
        mode: "queue.local".into(),
        batch: "batch-7".into(),
        version: 3,
        head: "h7".into(),
        ..Step::default()
    };
    (
        Carry {
            repos: [("spira".to_string(), rc)].into(),
            ..Carry::default()
        },
        step,
    )
}

fn notified(acts: &[Act]) -> Vec<Step> {
    acts.iter()
        .filter(|a| a.effect == NOTIFY)
        .map(|a| serde_json::from_str(&a.input).unwrap())
        .collect()
}

#[test_id(tgwh3z0)]
#[test]
fn a_push_or_land_that_failed_for_a_reason_still_tells_its_refusal() {
    for (state, effect, subject) in [
        (
            State::Pushing,
            PUSH,
            "batch batch-7 not landed — the fast-forward was refused",
        ),
        (
            State::Landing,
            LAND,
            "batch batch-7 pushed but not landed on the store",
        ),
    ] {
        let (carry, step) = waiting_in(state);
        let (next, acts) = on_outcome(&carry, effect, false, "refused: not an ancestor", &step, 1);
        assert_eq!(
            notified(&acts)
                .iter()
                .map(|s| s.subject.as_str())
                .collect::<Vec<_>>(),
            [subject]
        );
        assert_eq!(
            next.repos.get("spira").map_or(State::Idle, |r| r.state),
            State::Idle,
            "{effect}"
        );
        assert_eq!(
            next.repos.get("spira").and_then(|r| r.batch.clone()),
            None,
            "{effect}"
        );
    }
}

#[test_id(tndqfxh)]
#[test]
fn a_judgement_that_failed_for_a_reason_is_a_failed_judgement() {
    let (carry, step) = waiting_in(State::Judging);
    let (next, acts) = on_outcome(
        &carry,
        JUDGEMENT,
        false,
        "SPIRA_BATCHER_ENABLE=0: no judgement",
        &step,
        1,
    );
    let told = notified(&acts);
    assert_eq!(
        told.iter()
            .map(|s| (s.subject.as_str(), s.body.as_str()))
            .collect::<Vec<_>>(),
        [(
            "judgement for batch-7 failed",
            "the judgement did not start: SPIRA_BATCHER_ENABLE=0: no judgement"
        )]
    );
    assert_eq!(next.repos["spira"].state, State::Idle);
}

/// A store that refuses `land` and answers `show-batch` with the batch in `state`.
struct RefusingStore(&'static str);

impl spira_store::lc_call::Transport for RefusingStore {
    fn exchange(
        &self,
        argv: &[String],
        _: Option<&str>,
        _: std::time::Duration,
    ) -> Result<spira_store::lc_call::Reply, String> {
        let (code, out, err) = match argv.first().map(String::as_str) {
            Some("land") => (
                3,
                String::new(),
                "refused: expectation mismatch".to_string(),
            ),
            Some("show-batch") => (
                0,
                format!(r#"{{"state":"{}","version":4}}"#, self.0),
                String::new(),
            ),
            _ => (2, String::new(), format!("unexpected verb {argv:?}")),
        };
        Ok(spira_store::lc_call::Reply {
            code,
            out,
            err,
            read_ended: false,
        })
    }
}

fn land_against(state: &'static str) -> Result<String, String> {
    let client =
        spira_store::lc_call::LcClient::over(std::sync::Arc::new(RefusingStore(state)), true);
    let lc = queue::real::RealLc {
        bin: None,
        client: Some(client),
    };
    edge::land_on(&lc, &waiting_in(State::Landing).1)
}

#[test_id(tq371jv)]
#[test]
fn a_land_refused_because_the_batch_already_landed_succeeds() {
    assert_eq!(land_against("LANDED"), Ok("{}".to_string()));
}

#[test_id(tu8ceq6)]
#[test]
fn a_land_refused_while_the_batch_is_not_landed_is_still_refused() {
    let refused = land_against("GREEN").expect_err("a GREEN batch was not landed");
    assert!(
        refused.starts_with("spira-lc land refused for batch-7 (rc=3)"),
        "{refused}"
    );
}

fn topics_of(acts: &[Act]) -> Vec<String> {
    acts.iter()
        .filter(|a| a.effect == PR_TOPIC)
        .map(|a| a.input.clone())
        .collect()
}

#[test_id(tvxjfoh)]
#[test]
fn a_batch_pr_the_forge_shows_closed_is_told_closed_once() {
    let closed = with(Repo {
        pr_state: PrState::Closed,
        check: Check::None,
        ..busy().repos["spira"].clone()
    });
    let (carry, acts) = real::decide(&Carry::default(), &closed);
    let said = topics_of(&acts);
    assert_eq!(said.len(), 1, "{acts:?}");
    assert!(
        said[0].contains("\"CLOSED\"") && said[0].contains("pr/spira/88"),
        "{said:?}"
    );
    assert!(
        topics_of(&real::decide(&carry, &closed).1).is_empty(),
        "told once"
    );
}

#[test_id(t03c1e4)]
#[test]
fn a_batch_record_gone_before_its_end_was_read_leaves_no_open_pr_to_republish() {
    let (carry, acts) = real::decide(&Carry::default(), &busy());
    assert_eq!(topics_of(&acts).len(), 1, "the open PR is told");
    assert!(!carry.repos["spira"].told.open_topics("spira").is_empty());
    let (carry, _) = real::decide(&carry, &idle());
    assert!(
        carry.repos["spira"].told.open_topics("spira").is_empty(),
        "a restart republishes no PR whose record is gone"
    );
}
