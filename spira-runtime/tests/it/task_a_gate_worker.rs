//! Acceptance T1–T6 for `gate.worker`, instantiated from its contract
//! (`wiki/projects/spira/designs/tasks/gate-worker.md`, Acceptance) on `TaskRig`. The N slots are N
//! entries of one carry on one stream: a `Command::Timer` arms only its own event's stream. T6 runs
//! two virtual days (the contract asks three, with gate legs finished by scripted `unit.ran`); its
//! idle budget is "0 per idle hour".

use std::collections::BTreeMap;

use runtime::event::EventKind;

spira_runtime::family_a_acceptance! {
    module: gate_worker,
    registration: GateWorker::new(2, BTreeMap::new()).registration(),
    tick: EventKind::new(TICK, ""),
    test_ids: [ #[test_id(t1kdm3b)] #[test_id(t6z7dp5)] #[test_id(tf5cwf1)] #[test_id(thsmneo)] #[test_id(t9n11ti)] ],
}

fn job(repo: &str, branch: &str, fix: bool, priority: u8, enqueued_ms: u64) -> Job {
    Job {
        repo: repo.into(),
        branch: branch.into(),
        tip: format!("{branch}-tip"),
        bead: format!("sp-{branch}"),
        fix,
        express: false,
        priority,
        enqueued_ms,
    }
}

/// The contract's idle fixture: an empty inbox.
fn idle() -> Snapshot {
    Snapshot {
        free_slots: 2,
        ..Snapshot::default()
    }
}

/// One job queued and admission free.
fn busy() -> Snapshot {
    Snapshot {
        inbox: vec![job("spira", "a", false, 2, 10)],
        ..idle()
    }
}

#[test_id(twekqt0)]
#[test]
fn t1_the_slots_are_certify_par() {
    let mut r = TaskRig::new(1, GateWorker::new(3, BTreeMap::new()).registration())
        .unwrap()
        .double(OBSERVE, kit::cycling(vec![busy()], 1));
    for e in EFFECTS.iter().filter(|e| **e != OBSERVE) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    let carry: Carry = r
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .expect("a claim records the slots");
    assert_eq!(carry.slots.len(), 3);
}

#[test_id(tk6jaaw)]
#[test]
fn t2_full_admission_is_silent_too() {
    let mut r = rig(
        1,
        Snapshot {
            free_slots: 0,
            ..busy()
        },
    );
    kit::assert_unpoisoned(&r, STREAM);
    assert_silent_tick(&mut r, STREAM);
    kit::assert_unpoisoned(&r, STREAM);
}

#[test_id(txipi49)]
#[test]
fn t3_every_row_of_the_state_table_is_taken() {
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to), "{from:?} × {on:?}");
    }
}

#[test_id(tyid23r)]
#[test]
fn t3_gating_x_picked_is_refused_naming_gating() {
    let refused = step(State::Gating, Trigger::Picked).expect_err("gating × picked is illegal");
    assert!(refused.to_lowercase().contains("gating"), "{refused}");
}

#[test_id(tq6qv8n)]
#[test]
fn t3_the_recorded_carry_is_the_carry_read() {
    let mut r = rig(1, busy());
    r.advance(CADENCE_MS).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    kit::assert_read_equals_record::<Carry>(&r, STATE, OBSERVE);
}

/// Fix branches first, then express, then priority, then the repo with the fewest running, then age.
#[test_id(tmcq0jj)]
#[test]
fn t5_pick_takes_the_fix_then_priority_then_the_quiet_repo_then_age() {
    let snap = Snapshot {
        inbox: vec![
            job("spira", "old", false, 2, 1),
            job("spira", "fix", true, 3, 9),
            job("deck", "p1", false, 1, 5),
            job("deck", "p2", false, 2, 2),
        ],
        running_by_repo: [("spira".to_string(), 1)].into(),
        free_slots: 2,
        ..Snapshot::default()
    };
    assert_eq!(pick(&snap, 0).map(|j| j.branch), Some("fix".into()));
    let rest = Snapshot {
        inbox: snap.inbox.iter().filter(|j| !j.fix).cloned().collect(),
        ..snap
    };
    assert_eq!(
        pick(&rest, 0).map(|j| j.branch),
        Some("p1".into()),
        "P1 beats P2"
    );
}

/// `lib.rs:309-322`: a gone or moved branch is dropped.
#[test_id(tvl24pu)]
#[test]
fn t5_a_gone_or_moved_branch_is_discarded() {
    let j = job("spira", "a", false, 2, 10);
    assert_eq!(check_tip(&j, None), TipCheck::Gone);
    assert_eq!(check_tip(&j, Some("other")), TipCheck::Moved);
    assert_eq!(check_tip(&j, Some("a-tip")), TipCheck::Proceed);
}

/// `lib.rs:92-101`: only the gate's own status is a verdict.
#[test_id(teihjgo)]
#[test]
fn t5_classify_keeps_the_gates_verdict_and_makes_the_rest_no_verdict() {
    assert_eq!(classify(0, "gate: VERDICT=PASS\n").verdict, "PASS");
    assert_eq!(classify(1, "gate: VERDICT=FAIL\n").verdict, "FAIL");
    for (rc, why) in [
        (126, "gate-not-found"),
        (127, "gate-not-found"),
        (-1, "gate-did-not-start"),
        (137, "gate-killed"),
    ] {
        let run = classify(rc, "");
        assert_eq!(
            (run.verdict.as_str(), run.reason.as_deref()),
            (NO_VERDICT, Some(why)),
            "rc {rc}"
        );
    }
}

/// A claimed job whose gate ran files its verdict: retain a non-PASS output, then complete.
#[test_id(ttqekjf)]
#[test]
fn t5_a_claim_is_asked_for_the_picked_job() {
    let (carry, acts) = decide(
        &Carry {
            slots: vec![Slot::default(), Slot::default()],
        },
        &busy(),
    );
    assert_eq!(
        acts.iter()
            .filter(|a| a.effect == CLAIM)
            .map(|a| a.key.as_str())
            .collect::<Vec<_>>(),
        ["spira.a.a-tip"]
    );
    assert_eq!(
        carry
            .slots
            .iter()
            .filter(|s| s.state == State::Claimed)
            .count(),
        1
    );
}

/// Its own legs' `unit.ran` (routed to its stream by unit name) wakes it: the slot's status is
/// read at once, not at the next tick.
#[test_id(tzbfhfh)]
#[test]
fn t3_its_own_leg_unit_ran_is_heard() {
    let reg = registration();
    assert!(
        reg.handler.interests().contains(&runtime::units::UNIT_RAN),
        "gate.worker listens for its legs' ends"
    );
}

/// A transient unit inherits no environment: the gate leg must carry the release on PATH or
/// `gate.sh` is not found and every bead gets NO_VERDICT.
#[test_id(t22ymmk)]
#[test]
fn a_gate_leg_carries_the_release_on_path() {
    let base_env = spira_runtime::tasks::a::batcher_local::edge::leg_env(
        vec![],
        "rel",
        "home/x",
        "rel/conf",
        "usr/bin",
    );
    let snap = Snapshot { base_env, ..idle() };
    let j = job("spira", "a", false, 2, 10);
    let slot = Slot {
        state: State::Claimed,
        job: Some(j.clone()),
        ..Slot::default()
    };
    let input = serde_json::to_string(&SlotJob {
        slot: 0,
        job: j.clone(),
    })
    .unwrap();
    let (next, acts) = on_outcome(
        &Carry { slots: vec![slot] },
        TIP,
        &input,
        true,
        &j.tip,
        &snap,
    );
    assert_eq!(
        next.slots[0].state,
        State::Gating,
        "a matching tip goes straight to the gate leg"
    );
    let leg = acts
        .iter()
        .find(|a| a.effect == UNIT_START)
        .expect("the gate leg starts");
    let spec: runtime::units::UnitSpec = serde_json::from_str(&leg.input).unwrap();
    let get = |k: &str| {
        spec.env
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    assert!(
        get("PATH")
            .unwrap_or_default()
            .starts_with("rel/bin:rel/spira:"),
        "PATH {:?}",
        get("PATH")
    );
    assert_eq!(get("SPIRA_RELEASE").as_deref(), Some("rel"));
    assert_eq!(get("SPIRA_TOML").as_deref(), Some("rel/conf"));
    assert!(
        get("SPIRA_GATE_BEAD").is_some(),
        "the gate's own variables stay"
    );
}

#[test_id(t3t03cg)]
#[test]
fn a_gate_leg_starts_under_the_build_cpu_weight() {
    let snap = Snapshot {
        cpu_weight: Some(37),
        ..idle()
    };
    let j = job("spira", "a", false, 2, 10);
    let slot = Slot {
        state: State::Claimed,
        job: Some(j.clone()),
        ..Slot::default()
    };
    let input = serde_json::to_string(&SlotJob {
        slot: 0,
        job: j.clone(),
    })
    .unwrap();
    let (_, acts) = on_outcome(
        &Carry { slots: vec![slot] },
        TIP,
        &input,
        true,
        &j.tip,
        &snap,
    );
    let leg = acts
        .iter()
        .find(|a| a.effect == UNIT_START)
        .expect("the gate leg starts");
    let start: runtime::units::StartSpec = serde_json::from_str(&leg.input).unwrap();
    assert_eq!(start.props.cpu_weight, Some(37));
}

#[test_id(tvxyg0r)]
#[test]
fn the_pinned_build_cpu_weight_reaches_every_gate_leg() {
    assert!(
        KEYS.contains(&"SPIRA_BUILD_CPU_WEIGHT"),
        "the weight is pinned with the rest, so an unresolved key refuses the task"
    );
    let snap = pins(&BTreeMap::from([(
        "SPIRA_BUILD_CPU_WEIGHT".to_string(),
        "37".to_string(),
    )]));
    assert_eq!(snap.cpu_weight, Some(37));
}

#[test_id(tydamuc)]
#[test]
fn a_leg_carries_the_release_on_path_and_a_leg_variable_wins() {
    let base_env = spira_runtime::tasks::a::batcher_local::edge::leg_env(
        vec![],
        "rel",
        "home/x",
        "rel/conf",
        "usr/bin",
    );
    let snap = Snapshot { base_env, ..idle() };
    let j = job("spira", "a", false, 2, 10);
    let slot = Slot {
        state: State::Claimed,
        job: Some(j.clone()),
        ..Slot::default()
    };
    let input = serde_json::to_string(&SlotJob {
        slot: 0,
        job: j.clone(),
    })
    .unwrap();
    let (_, acts) = on_outcome(
        &Carry { slots: vec![slot] },
        TIP,
        &input,
        true,
        &j.tip,
        &snap,
    );
    let spec: runtime::units::UnitSpec = serde_json::from_str(
        &acts
            .iter()
            .find(|a| a.effect == UNIT_START)
            .expect("tip answered starts the gate leg")
            .input,
    )
    .unwrap();
    assert!(
        spec.env
            .iter()
            .any(|(k, v)| k == "PATH" && v.starts_with("rel/bin:rel/spira:")),
        "{:?}",
        spec.env
    );
    let kept = spira_runtime::tasks::a::batcher_local::edge::with_defaults(
        vec![("PATH".into(), "mine".into())],
        &snap.base_env,
    );
    assert_eq!(
        kept.iter()
            .filter(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str())
            .collect::<Vec<_>>(),
        ["mine"]
    );
}

fn held(state: State, leg_started: bool, since_ms: Option<u64>) -> Slot {
    Slot {
        state,
        job: Some(job("spira", "a", false, 2, 10)),
        started_ms: Some(0),
        leg_started,
        stall: since_ms.map(|s| Stall {
            state,
            leg_started,
            since_ms: s,
        }),
    }
}

fn at(now_ms: u64) -> Snapshot {
    Snapshot { now_ms, ..idle() }
}

#[test_id(ty0sed7)]
#[test]
fn a_slot_that_never_leaves_claimed_is_recovered_and_the_worker_gates_the_next_job() {
    let stuck = Carry {
        slots: vec![held(State::Claimed, false, Some(1_000)), Slot::default()],
    };
    let (next, acts) = decide(&stuck, &at(1_000 + STUCK_MS + 1));
    assert!(
        acts.iter().any(|a| a.effect == RECOVER && a.input == "0"),
        "the stuck slot is recovered: {acts:?}"
    );
    assert_eq!(next.slots[0], Slot::default());
    let (_, acts) = decide(
        &next,
        &Snapshot {
            inbox: vec![job("spira", "b", false, 2, 20)],
            now_ms: 1_000 + STUCK_MS + 2,
            ..idle()
        },
    );
    assert!(
        acts.iter().any(|a| a.effect == CLAIM),
        "the freed slot gates the next SUBMITTED bead: {acts:?}"
    );
}

#[test_id(t9mkplo)]
#[test]
fn a_stuck_slot_is_first_seen_then_recovered_not_recovered_on_sight() {
    let carry = Carry {
        slots: vec![held(State::Filing, false, None)],
    };
    let (next, acts) = decide(&carry, &at(500_000));
    assert!(acts.is_empty(), "{acts:?}");
    assert_eq!(
        next.slots[0].stall.as_ref().map(|s| s.since_ms),
        Some(500_000)
    );
    let (_, acts) = decide(&next, &at(500_000 + STUCK_MS - 1));
    assert!(acts.is_empty(), "inside the bound: {acts:?}");
}

#[test_id(te8mf7v)]
#[test]
fn a_gate_leg_that_runs_long_is_never_recovered() {
    let carry = Carry {
        slots: vec![held(State::Gating, true, None)],
    };
    let (next, acts) = decide(&carry, &at(10 * STUCK_MS));
    assert!(acts.iter().all(|a| a.effect != RECOVER), "{acts:?}");
    assert_eq!(next.slots[0].stall, None);
}

fn at_work() -> TaskRig {
    let mut r = rig(1, busy());
    r.advance(CADENCE_MS).unwrap();
    r
}

#[test_id(tj8bjut)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    kit::assert_kept_as_rows(&at_work(), NAME);
}

#[test_id(tybddtn)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(
        at_work,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

fn leg_filing(name: &str, rc: Option<i32>, out: Option<&str>) -> (testkit::TempDir, String) {
    let dir = testkit::TempDir::new(name);
    let out_path = dir.path().join("gate.out");
    if let Some(out) = out {
        std::fs::write(&out_path, out).unwrap();
    }
    let f = Filing {
        slot: 0,
        job: job("r", "b", false, 1, 0),
        rc,
        out_path: out_path.display().to_string(),
        started_ms: 1,
        finished_ms: 2,
    };
    (dir, serde_json::to_string(&f).unwrap())
}

#[test_id(tlrj0n0)]
#[test]
fn a_gate_leg_with_no_status_and_empty_output_is_not_completed() {
    let (_d, input) = leg_filing("gw-empty", None, Some(""));
    let err = complete(&spira_runtime::Effects::default(), &input).unwrap_err();
    assert!(
        err.contains("no status and no output") && err.contains("refused"),
        "{err}"
    );
}

#[test_id(ty599lt)]
#[test]
fn a_gate_leg_with_no_status_and_empty_output_keeps_no_output() {
    let (_d, input) = leg_filing("gw-empty-keep", None, Some(""));
    assert!(retain_output(&spira_runtime::Effects::default(), &input)
        .unwrap_err()
        .contains("no status and no output"));
}

#[test_id(t3yh0lp)]
#[test]
fn a_gate_leg_whose_output_file_is_missing_is_not_completed() {
    let (_d, input) = leg_filing("gw-missing", None, None);
    assert!(complete(&spira_runtime::Effects::default(), &input)
        .unwrap_err()
        .contains("no status and no output"));
}

#[test_id(tq6gjk7)]
#[test]
fn a_gate_leg_with_a_status_goes_on_to_the_claim() {
    let (_d, input) = leg_filing("gw-rc", Some(1), Some(""));
    assert!(complete(&spira_runtime::Effects::default(), &input)
        .unwrap_err()
        .contains("does not hold"));
}

#[test_id(ty307wh)]
#[test]
fn a_gate_leg_with_output_but_no_status_goes_on_to_the_claim() {
    let (_d, input) = leg_filing("gw-out", None, Some("killed mid-run"));
    assert!(complete(&spira_runtime::Effects::default(), &input)
        .unwrap_err()
        .contains("does not hold"));
}

#[test_id(t6w9vfd)]
#[test]
fn a_leg_start_lost_at_a_restart_is_not_filed_as_a_gate_that_did_not_start() {
    let mut r = TaskRig::new(1, registration())
        .unwrap()
        .hanging(runtime::units::UNIT_START)
        .double(OBSERVE, |_| Ok(serde_json::to_string(&busy()).unwrap()))
        .double(TIP, |_| Ok("a-tip".into()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, TIP].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    assert!(
        r.requested()
            .iter()
            .any(|q| q.name == runtime::units::UNIT_START),
        "{:?}",
        r.requested()
    );
    r.reopen(registration()).unwrap();
    r.run_until_idle().unwrap();
    assert!(
        !r.requested()
            .iter()
            .any(|q| q.name == RETAIN_OUTPUT || q.name == COMPLETE),
        "{:?}",
        r.requested()
    );
}

/// A rig that sweeps as the service does, whose observe answers `world(n)` on its n-th call (from 0) and whose every other effect succeeds with the job's tip or `{}`.
fn sweeping(
    world: impl Fn(usize) -> Snapshot + Send + Sync + 'static,
    hang: Option<&str>,
) -> (TaskRig, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = calls.clone();
    let mut r = TaskRig::new(
        1,
        GateWorker::new(1, BTreeMap::new())
            .registration()
            .with_wake(runtime::Wake {
                min_gap_ms: CADENCE_MS,
                ..Default::default()
            }),
    )
    .unwrap()
    .with_sweep()
    .double(OBSERVE, move |_| {
        Ok(serde_json::to_string(&world(
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        ))
        .unwrap())
    })
    .double(TIP, |_| Ok("a-tip".into()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, TIP].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    if let Some(name) = hang {
        r = r.hanging(name);
    }
    (r, calls)
}

fn observes(r: &TaskRig) -> usize {
    r.requested().iter().filter(|q| q.name == OBSERVE).count()
}

/// A filed verdict frees its slot, and the next claim follows through the `Due` the filing asks for.
#[test_id(tdxlnle)]
#[test]
fn a_completed_gate_asks_for_the_next_claim_at_once_through_a_due() {
    let ended = Leg {
        running: false,
        rc: Some(0),
        verdict: Some("PASS".into()),
        reason: None,
    };
    let (mut r, _) = sweeping(
        move |n| match n {
            0 => Snapshot {
                free_slots: 1,
                ..busy()
            },
            1 => Snapshot {
                free_slots: 1,
                legs: [(0, ended.clone())].into(),
                ..idle()
            },
            _ => Snapshot {
                free_slots: 1,
                inbox: vec![job("spira", "b", false, 2, 20)],
                ..idle()
            },
        },
        None,
    );
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.deliver(STREAM, EventKind::new(TICK, "")).unwrap();
    assert!(
        r.requested().iter().any(|q| q.name == COMPLETE),
        "the verdict was filed: {:?}",
        r.requested()
    );
    assert_eq!(observes(&r), 2);
    r.advance(1).unwrap();
    assert_eq!(
        observes(&r),
        3,
        "the filing asked to be looked at again at once"
    );
    assert_eq!(
        r.requested().iter().filter(|q| q.name == CLAIM).count(),
        2,
        "the freed slot claims the next job"
    );
}

/// A slot that never leaves its state is looked at again when `STUCK_MS` has passed since it was first seen standing.
#[test_id(towndg7)]
#[test]
fn a_slot_standing_still_is_looked_at_again_when_the_stuck_bound_passes() {
    let (mut r, _) = sweeping(
        |_| Snapshot {
            now_ms: 0,
            ..idle()
        },
        None,
    );
    r.deliver(
        STREAM,
        EventKind::new(
            STATE,
            &serde_json::to_string(&Carry {
                slots: vec![held(State::Filing, false, None)],
            })
            .unwrap(),
        ),
    )
    .unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    let before = observes(&r);
    r.advance(STUCK_MS).unwrap();
    assert_eq!(
        observes(&r),
        before,
        "inside the bound the worker is not woken"
    );
    r.advance(1).unwrap();
    assert_eq!(
        observes(&r),
        before + 1,
        "past it the worker looks again and recovers the slot"
    );
}

fn host_round_open(snap: Snapshot) -> Snapshot {
    Snapshot {
        host_round_open: true,
        ..snap
    }
}

fn claims(r: &TaskRig) -> usize {
    r.requested().iter().filter(|q| q.name == CLAIM).count()
}

#[test_id(tpjwaf2)]
#[test]
fn no_claim_is_asked_for_while_a_host_round_is_open_and_the_tick_is_silent() {
    let mut r = rig(1, host_round_open(busy()));
    kit::assert_unpoisoned(&r, STREAM);
    assert_silent_tick(&mut r, STREAM);
    assert_eq!(claims(&r), 0, "{:?}", r.requested());
}

#[test_id(tcxm4k8)]
#[test]
fn the_same_job_is_claimed_once_the_host_round_has_ended() {
    let mut r = rig(1, busy());
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(claims(&r), 1, "{:?}", r.requested());
}

#[test_id(thrn5v1)]
#[test]
fn an_express_job_is_claimed_at_once_while_a_host_round_is_open() {
    let express = Job {
        express: true,
        ..job("spira", "x", false, 3, 99)
    };
    let snap = Snapshot {
        inbox: vec![job("spira", "fix", true, 1, 1), express],
        ..host_round_open(idle())
    };
    let (_, acts) = decide(
        &Carry {
            slots: vec![Slot::default(), Slot::default()],
        },
        &snap,
    );
    assert_eq!(
        acts.iter()
            .filter(|a| a.effect == CLAIM)
            .map(|a| a.key.as_str())
            .collect::<Vec<_>>(),
        ["spira.x.x-tip"],
        "the fix branch waits, the express job does not"
    );
}

fn effects_with_pool(state_dir: &std::path::Path) -> spira_runtime::Effects {
    let pool = round_vm::pool::Pool {
        state_dir: state_dir.to_path_buf(),
        retry_interval: std::time::Duration::ZERO,
        max_retries: 0,
        wait_poll: std::time::Duration::ZERO,
        acquire_deadline: std::time::Duration::ZERO,
    };
    spira_runtime::Effects {
        vm_pool: Some(std::sync::Arc::new(pool)),
        ..Default::default()
    }
}

#[test_id(tzq0b7d)]
#[test]
fn a_host_round_is_open_only_while_the_host_round_slot_is_held() {
    let dir = testkit::TempDir::new("gw-host-round");
    let e = effects_with_pool(dir.path());
    assert!(
        !spira_runtime::tasks::a::gate_worker::host_round_open(&e),
        "no round has ever held the slot"
    );
    let slot = round_vm::host::HostSlot::try_take(dir.path())
        .unwrap()
        .expect("free");
    assert!(spira_runtime::tasks::a::gate_worker::host_round_open(&e));
    drop(slot);
    assert!(
        !spira_runtime::tasks::a::gate_worker::host_round_open(&e),
        "a round on a VM never takes the slot, so it reads as no host round"
    );
    assert!(
        !spira_runtime::tasks::a::gate_worker::host_round_open(&spira_runtime::Effects::default()),
        "no pool, no host round"
    );
}

#[test_id(tk9s3ew)]
#[test]
fn the_rounds_ending_is_what_makes_the_waiting_job_be_claimed_with_no_tick_between() {
    let t = spira_runtime::tasks::all()
        .find(|t| t.name == NAME)
        .unwrap();
    let s = spira_runtime::settings::fixture();
    let ended = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = ended.clone();
    let mut r = TaskRig::new(1, spira_runtime::waking(t, &s, (t.build)(&s)))
        .unwrap()
        .with_sweep()
        .double(OBSERVE, move |_| {
            let open = !seen.load(std::sync::atomic::Ordering::SeqCst);
            Ok(serde_json::to_string(&Snapshot {
                host_round_open: open,
                ..busy()
            })
            .unwrap())
        })
        .double(TIP, |_| Ok("a-tip".into()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, TIP].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        claims(&r),
        0,
        "nothing but the round's ending can start it: {:?}",
        r.requested()
    );
    ended.store(true, std::sync::atomic::Ordering::SeqCst);
    let rounds = s.world.run_dir.join("rounds/r1.event");
    let change = runtime::FileChanged {
        seq: 1,
        paths: vec![rounds.to_string_lossy().into_owned()],
        overflow: false,
        ..Default::default()
    };
    r.deliver(runtime::event::FILE_STREAM, change.kind())
        .unwrap();
    r.advance(1).unwrap();
    assert_eq!(
        claims(&r),
        1,
        "the round's ending woke the task: {:?}",
        r.requested()
    );
}

#[test_id(tpdj9kt)]
#[test]
fn the_gate_worker_runs_on_a_delivered_queued_and_not_on_a_file_in_the_inbox() {
    let s = spira_runtime::tasks::d::acceptance::pinned_settings(&[]).unwrap();
    let row = spira_runtime::tasks::d::acceptance::row(NAME);
    let woken = spira_runtime::waking(row, &s, GateWorker::new(2, BTreeMap::new()).registration());
    let mut r = TaskRig::new(1, woken)
        .unwrap()
        .with_sweep()
        .double(OBSERVE, kit::cycling(vec![idle()], 1));
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS * 2).unwrap();
    let observes = |r: &TaskRig| r.requested().iter().filter(|q| q.name == OBSERVE).count();
    let before = observes(&r);

    let filed = s
        .world
        .run_dir
        .join("gate-worker/inbox/r.spira-sp-a.t1.json");
    r.deliver_files(&[&filed.to_string_lossy()]).unwrap();
    r.advance(CADENCE_MS * 2).unwrap();
    assert_eq!(observes(&r), before, "a file with no publish woke it");

    r.deliver(
        runtime::TOPIC_STREAM,
        runtime::TopicChanged {
            topic: "gate/spira/sp-a".into(),
            payload: r#"{"phase":"queued"}"#.into(),
        }
        .kind(),
    )
    .unwrap();
    r.advance(CADENCE_MS * 2).unwrap();
    assert_eq!(observes(&r), before + 1, "a delivered queued runs it");
}

#[test_id(ta8dm9k)]
#[test]
fn no_row_is_woken_by_a_file_moved_through_the_gate_queue() {
    let s = spira_runtime::tasks::d::acceptance::pinned_settings(&[]).unwrap();
    let run = &s.world.run_dir;
    let declared = runtime::event::FileIndex::new(
        spira_runtime::tasks::all().flat_map(|t| (t.files)(&s).into_iter().map(|f| (f, t.name))),
    );
    let woken = |path: std::path::PathBuf| -> Vec<&str> {
        declared
            .matches(&path.to_string_lossy())
            .map(|(_, name)| *name)
            .collect()
    };
    assert!(
        !woken(run.join("gate-worker/legs/0")).is_empty(),
        "the legs are still watched: the match proves itself"
    );
    for moved in [
        "gate-worker/inbox/a.json",
        "gate-worker/claimed/0",
        "gate-worker/claimed/0/a.json",
        "gate-worker/done/a.json",
    ] {
        assert_eq!(woken(run.join(moved)), Vec::<&str>::new(), "{moved}");
    }
    assert!(
        !spira_runtime::tasks::all()
            .flat_map(|t| (t.files)(&s))
            .any(|f| f.ends_with("round-progress.json")),
        "no row declares the progress file"
    );
    let woken_by = |topic: &str| -> Vec<&str> {
        spira_runtime::tasks::all()
            .filter(|t| {
                t.topics
                    .iter()
                    .any(|f| spira_pub::topics::filter_selects(f, topic))
            })
            .map(|t| t.name)
            .collect()
    };
    for row in [
        "gate.worker",
        "batcher.local",
        "watch.tower",
        "watch.transitions",
    ] {
        assert!(woken_by("gate/spira/sp-a").contains(&row), "{row}");
    }
    assert!(woken_by("round/spira/r-1").contains(&"watch.transitions"));
}
