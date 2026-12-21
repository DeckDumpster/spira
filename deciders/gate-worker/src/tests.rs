use super::*;
use decider::{Asked, Facts};
use unit_model::{Exit, UnitHandle};

const NOW: u64 = 1_000_000;

fn config() -> Config {
    Config {
        run_dir: "run-pin".into(),
        lock_wait: 5_400,
        cpu_weight: None,
        io_some_avg10_max: 20.0,
        cpu_some_avg10_max: 80.0,
        mem_available_min_mib: 1024,
    }
}

fn job(repo: &str, branch: &str, tip: &str) -> Job {
    Job {
        repo: repo.into(),
        branch: branch.into(),
        tip: tip.into(),
        bead: "b".into(),
        ..Job::default()
    }
}

fn snapshot(inbox: Vec<Job>) -> Snapshot {
    Snapshot {
        inbox,
        run_dir: "run-pin".into(),
        ..Snapshot::default()
    }
}

fn slot(state: State, j: &Job) -> Slot {
    Slot {
        state,
        job: Some(j.clone()),
        started_ms: Some(10),
        ..Slot::default()
    }
}

fn gating(j: &Job) -> Slot {
    Slot {
        leg_started: true,
        ..slot(State::Gating, j)
    }
}

fn carry(mut slots: Vec<Slot>) -> Carry {
    if slots.last().is_none_or(|s| s.job.is_some()) {
        slots.push(Slot::default());
    }
    Carry {
        slots,
        ..Carry::default()
    }
}

fn turn(carried: &Carry, event: Event, now_ms: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts: Ok(&facts),
        delivered: &[],
        carried,
        config: &config(),
    })
}

fn observed(carried: &Carry, snap: &Snapshot) -> Decision<Carry> {
    observed_at(carried, snap, NOW)
}

fn observed_at(carried: &Carry, snap: &Snapshot, now: u64) -> Decision<Carry> {
    turn(
        carried,
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(snap).unwrap()),
        },
        now,
    )
}

fn answer(carried: &Carry, name: &str, j: &Job, slot: usize, outcome: Outcome) -> Decision<Carry> {
    turn(
        carried,
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: slot_input(slot, j),
            },
            outcome,
        },
        NOW,
    )
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn failed() -> Outcome {
    Outcome::Failed("no".into())
}

fn timed_out() -> Outcome {
    Outcome::TimedOut {
        lost_at_restart: false,
    }
}

fn lost() -> Outcome {
    Outcome::TimedOut {
        lost_at_restart: true,
    }
}

fn ok(body: &str) -> Outcome {
    Outcome::Succeeded(body.into())
}

#[test_id(tovn19u)]
#[test]
fn a_wake_asks_the_observe_with_the_carry_at_one_slot_past_the_last_one_holding_a_job() {
    let j = job("r", "b", "t");
    let carried = carry(vec![
        Slot::default(),
        Slot::default(),
        slot(State::Claimed, &j),
        Slot::default(),
        Slot::default(),
    ]);
    let d = turn(&carried, Event::Woke, NOW);
    let [Effect::Probe(probe)] = d.effects.as_slice() else {
        panic!("{:?}", d.effects)
    };
    assert_eq!((probe.name.as_str(), probe.deadline_ms), (OBSERVE, 5_000));
    let asked: Carry = serde_json::from_str(&probe.input).unwrap();
    assert_eq!(asked.slots.len(), 4);
}

fn ran(owner: &str) -> Event {
    let key = leg_key(0, "gate", &job("r", "b", "t"));
    Event::Heard {
        tag: UNIT_RAN.into(),
        body: serde_json::to_string(&UnitRan {
            handle: UnitHandle::of(owner, &key).unwrap(),
            exit: Exit::Code(0),
            duration_ms: 1,
        })
        .unwrap(),
    }
}

#[test_id(to61upp)]
#[test]
fn the_end_of_a_leg_it_started_asks_the_observe_and_the_end_of_any_other_unit_asks_nothing() {
    let carried = carry(vec![Slot::default()]);
    let own = turn(&carried, ran(NAME), NOW);
    assert!(matches!(own.effects.as_slice(), [Effect::Probe(p)] if p.name == OBSERVE));
    let foreign = turn(&carried, ran("somebody-else"), NOW);
    assert_eq!((foreign.effects, foreign.next_wake_ms), (vec![], None));
}

#[test_id(tmhalg7)]
#[test]
fn an_idle_slot_claims_the_picked_job_and_records_the_claim_with_the_base_environment() {
    let j = job("r", "b", "t");
    let mut snap = snapshot(vec![j.clone()]);
    snap.base_env = vec![("SPIRA_TOML".into(), "cfg".into())];
    let d = observed(&carry(vec![Slot::default()]), &snap);
    let [claim] = requests(&d)[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (claim.name.as_str(), claim.key.as_str(), claim.deadline_ms),
        (CLAIM, "r.b.t", 5_000)
    );
    assert_eq!(claim.input, slot_input(0, &j));
    let held = &d.carry.slots[0];
    assert_eq!(
        (held.state, held.job.as_ref(), held.started_ms),
        (State::Claimed, Some(&j), Some(NOW))
    );
    assert_eq!(held.env, snap.base_env);
}

#[test_id(t65c6lf)]
#[test]
fn no_slot_claims_with_an_empty_inbox() {
    let carried = carry(vec![Slot::default()]);
    let d = observed(&carried, &snapshot(vec![]));
    assert_eq!((d.effects, d.carry), (vec![], carried.clone()));
}

#[test_id(tesk915)]
#[test]
fn a_pass_claims_one_job_and_wakes_for_the_next_so_the_headroom_is_read_again() {
    let jobs = vec![job("r", "a", "1"), job("r", "b", "2")];
    let d = observed(&carry(vec![Slot::default()]), &snapshot(jobs));
    assert_eq!(requests(&d).len(), 1);
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
    let d = observed(
        &carry(vec![Slot::default()]),
        &snapshot(vec![job("r", "a", "1")]),
    );
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(t0anpwd)]
#[test]
fn a_job_a_slot_already_holds_is_not_claimed_again() {
    let j = job("r", "b", "t");
    let held = carry(vec![slot(State::Claimed, &j), Slot::default()]);
    let d = observed(&held, &snapshot(vec![j]));
    assert!(names(&d).is_empty(), "{:?}", d.effects);
}

#[test_id(t7n0fad)]
#[test]
fn while_a_host_round_is_open_only_an_express_job_is_claimed() {
    let plain = job("r", "a", "1");
    let express = Job {
        express: true,
        ..job("r", "b", "2")
    };
    let mut snap = snapshot(vec![plain]);
    snap.host_round_open = true;
    assert!(names(&observed(&carry(vec![Slot::default()]), &snap)).is_empty());
    snap.inbox.push(express.clone());
    let d = observed(&carry(vec![Slot::default()]), &snap);
    assert_eq!(requests(&d)[0].key, express.key());
    assert!(
        startable_now(true, true) && !startable_now(false, true) && startable_now(false, false)
    );
}

fn running_leg() -> Leg {
    Leg {
        running: true,
        ..Leg::default()
    }
}

#[test_id(tr7h2dk)]
#[test]
fn a_round_for_one_repository_holds_back_only_that_repositorys_gates() {
    let (own, other) = (job("a", "x", "1"), job("b", "y", "2"));
    let mut snap = snapshot(vec![own.clone(), other.clone()]);
    snap.host_round_open = true;
    snap.host_round_repo = Some("a".into());
    let d = observed(&carry(vec![Slot::default()]), &snap);
    assert_eq!(requests(&d)[0].key, other.key());
    snap.inbox = vec![own.clone()];
    assert!(names(&observed(&carry(vec![Slot::default()]), &snap)).is_empty());
    let express = Job {
        express: true,
        ..own.clone()
    };
    snap.inbox = vec![express.clone()];
    let d = observed(&carry(vec![Slot::default()]), &snap);
    assert_eq!(requests(&d)[0].key, express.key());
}

#[test_id(tm4c8ws)]
#[test]
fn another_repositorys_round_leaves_a_running_gate_alone_and_headroom_still_gates_its_start() {
    let (own, other) = (job("a", "x", "1"), job("b", "y", "2"));
    let carried = carry(vec![gating(&own), gating(&other)]);
    let running = Leg {
        running: true,
        ..Leg::default()
    };
    let mut snap = snapshot(vec![]);
    snap.legs.insert(0, running.clone());
    snap.legs.insert(1, running);
    snap.host_round_open = true;
    snap.host_round_repo = Some("a".into());
    let d = observed(&carried, &snap);
    let [cancel] = requests(&d)[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (cancel.name.as_str(), cancel.input.as_str()),
        (CANCEL, slot_input(0, &own).as_str())
    );

    let mut short = snapshot(vec![other]);
    short.host_round_open = true;
    short.host_round_repo = Some("a".into());
    short.cpu_some_avg10 = Some(99.0);
    let busy = carry(vec![gating(&job("b", "z", "3")), Slot::default()]);
    short.legs.insert(0, running_leg());
    assert!(names(&observed(&busy, &short)).is_empty());
    short.cpu_some_avg10 = Some(1.0);
    assert_eq!(names(&observed(&busy, &short)).len(), 1);
}

#[test_id(taq8kwi)]
#[test]
fn a_fix_branch_is_picked_before_an_express_job_and_express_before_the_rest() {
    let plain = job("r", "a", "1");
    let express = Job {
        express: true,
        ..job("r", "b", "2")
    };
    let fix = Job {
        fix: true,
        ..job("r", "c", "3")
    };
    let snap = snapshot(vec![plain.clone(), express.clone(), fix.clone()]);
    assert_eq!(pick(&snap), Some(fix));
    let snap = Snapshot {
        inbox: vec![plain, express.clone()],
        ..snap
    };
    assert_eq!(pick(&snap), Some(express));
}

#[test_id(t74bld8)]
#[test]
fn the_repo_with_fewer_running_jobs_is_picked_before_an_older_job_and_a_lower_priority_number_before_both(
) {
    let busy = Job {
        enqueued_ms: 1,
        ..job("busy", "a", "1")
    };
    let idle = Job {
        enqueued_ms: 9,
        ..job("idle", "a", "1")
    };
    let mut snap = snapshot(vec![busy.clone(), idle.clone()]);
    snap.running_by_repo.insert("busy".into(), 2);
    assert_eq!(pick(&snap), Some(idle.clone()));
    assert_eq!(pick(&snapshot(vec![])), None);
    let urgent = Job {
        priority: 0,
        ..busy
    };
    let calm = Job {
        priority: 3,
        ..idle
    };
    snap.inbox = vec![calm, urgent.clone()];
    assert_eq!(pick(&snap), Some(urgent));
}

fn leg(rc: Option<i32>, verdict: &str) -> Leg {
    Leg {
        running: false,
        rc,
        verdict: Some(verdict.into()),
        reason: None,
    }
}

fn with_leg(mut snap: Snapshot, leg: Leg) -> Snapshot {
    snap.legs.insert(0, leg);
    snap
}

#[test_id(tubz960)]
#[test]
fn a_passing_leg_is_filed_without_keeping_its_output() {
    let j = job("r", "b", "t");
    let d = observed(
        &carry(vec![gating(&j)]),
        &with_leg(snapshot(vec![]), leg(Some(0), "PASS")),
    );
    let [complete] = requests(&d)[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (complete.name.as_str(), complete.key.as_str()),
        (COMPLETE, "done/r.b.t")
    );
    let filing: Filing = serde_json::from_str(&complete.input).unwrap();
    assert_eq!(
        (
            filing.rc,
            filing.started_ms,
            filing.finished_ms,
            filing.out_path
        ),
        (Some(0), 10, NOW, leg_paths("run-pin", 0, "gate", &j).0)
    );
    assert_eq!(d.carry.slots[0].state, State::Filing);
    assert!(!d.carry.slots[0].leg_started);
}

#[test_id(ta3zuoo)]
#[test]
fn a_failed_leg_keeps_its_output_before_it_is_filed() {
    let j = job("r", "b", "t");
    let d = observed(
        &carry(vec![gating(&j)]),
        &with_leg(snapshot(vec![]), leg(Some(1), "FAIL")),
    );
    assert_eq!(names(&d), [RETAIN_OUTPUT, COMPLETE]);
    assert_eq!(requests(&d)[0].key, "r.b.t.out");
    assert_eq!(requests(&d)[0].input, requests(&d)[1].input);
}

#[test_id(te2yih0)]
#[test]
fn a_leg_that_ended_with_no_verdict_is_kept_and_filed_like_a_failure() {
    let j = job("r", "b", "t");
    let ended = Leg {
        running: false,
        rc: None,
        verdict: None,
        reason: None,
    };
    let d = observed(&carry(vec![gating(&j)]), &with_leg(snapshot(vec![]), ended));
    assert_eq!(names(&d), [RETAIN_OUTPUT, COMPLETE]);
}

#[test_id(tdcpx40)]
#[test]
fn a_leg_still_running_or_not_yet_probed_leaves_its_slot_alone() {
    let j = job("r", "b", "t");
    let carried = carry(vec![gating(&j)]);
    let running = Leg {
        running: true,
        ..Leg::default()
    };
    for snap in [with_leg(snapshot(vec![]), running), snapshot(vec![])] {
        let d = observed(&carried, &snap);
        assert_eq!((d.effects, d.carry), (vec![], carried.clone()));
    }
}

#[test_id(tzlu08m)]
#[test]
fn a_claimed_file_the_slot_does_not_hold_is_returned_and_the_slots_own_is_left() {
    let own = job("r", "b", "t");
    let stray = job("mtg-cube", "b2", "t2");
    let carried = carry(vec![gating(&own)]);
    let mut snap = snapshot(vec![]);
    snap.claimed.insert(0, vec![own.clone(), stray.clone()]);
    let d = observed(&carried, &snap);
    assert_eq!(names(&d), [RETURN]);
    assert_eq!(requests(&d)[0].input, slot_input(0, &stray));
    assert_eq!(d.carry, carried);
}

#[test_id(ti6rujv)]
#[test]
fn every_claimed_file_of_a_slot_holding_nothing_is_returned() {
    let stray = job("r", "b", "t");
    let mut snap = snapshot(vec![]);
    snap.claimed.insert(1, vec![stray.clone()]);
    let d = observed(&carry(vec![Slot::default()]), &snap);
    assert_eq!(names(&d), [RETURN]);
    assert_eq!(requests(&d)[0].input, slot_input(1, &stray));
}

#[test_id(t62muqy)]
#[test]
fn a_slot_waiting_on_an_answer_is_recovered_once_it_has_not_moved_for_the_stuck_limit() {
    let j = job("r", "b", "t");
    let carried = carry(vec![slot(State::Claimed, &j)]);
    let first = observed_at(&carried, &snapshot(vec![]), 1_000);
    assert_eq!(first.carry.slots[0].stall.map(|s| s.since_ms), Some(1_000));
    assert_eq!(first.next_wake_ms, Some(1_000 + STUCK_MS + 1));
    let at_the_limit = observed_at(&first.carry, &snapshot(vec![]), 1_000 + STUCK_MS);
    assert!(names(&at_the_limit).is_empty());
    let past = observed_at(&first.carry, &snapshot(vec![]), 1_000 + STUCK_MS + 1);
    assert_eq!(names(&past), [RECOVER]);
    assert_eq!(
        (
            requests(&past)[0].key.as_str(),
            requests(&past)[0].input.as_str()
        ),
        ("0", "0")
    );
    assert_eq!(past.carry.slots[0], Slot::default());
}

#[test_id(tw7u34k)]
#[test]
fn a_gating_slot_with_a_started_leg_never_stalls_however_long_the_leg_runs() {
    let j = job("r", "b", "t");
    let running = with_leg(
        snapshot(vec![]),
        Leg {
            running: true,
            ..Leg::default()
        },
    );
    let mut carried = carry(vec![gating(&j)]);
    for at in [1_000, 1_000 + STUCK_MS * 5] {
        let d = observed_at(&carried, &running, at);
        assert!(names(&d).is_empty() && d.next_wake_ms.is_none(), "{d:?}");
        carried = d.carry;
    }
    assert!(carried.slots[0].stall.is_none());
}

#[test_id(tjpyimv)]
#[test]
fn a_claim_that_succeeded_asks_for_the_branch_tip_and_one_that_failed_frees_the_slot() {
    let j = job("r", "b", "t");
    let carried = carry(vec![slot(State::Claimed, &j)]);
    let d = answer(&carried, CLAIM, &j, 0, ok("slot 0 claimed r.b.t"));
    let [tip] = requests(&d)[..] else { panic!() };
    assert_eq!(
        (tip.name.as_str(), tip.key.as_str(), tip.input.as_str()),
        (TIP, "r.b.t", slot_input(0, &j).as_str())
    );
    assert_eq!(d.carry, carried);
    for outcome in [failed(), timed_out()] {
        let d = answer(&carried, CLAIM, &j, 0, outcome);
        assert_eq!(
            (d.effects, d.carry),
            (vec![], carry(vec![Slot::default(); 2]))
        );
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(txlad1i)]
#[test]
fn a_tip_that_matches_starts_the_gate_leg_as_a_unit_keyed_by_its_slot() {
    let j = job("r", "b", "abc");
    let carried = carry(vec![
        Slot::default(),
        Slot {
            env: vec![
                ("SPIRA_TOML".into(), "cfg".into()),
                ("HOME".into(), "h".into()),
            ],
            ..slot(State::Claimed, &j)
        },
    ]);
    let d = answer(&carried, TIP, &j, 1, ok("abc\n"));
    let [start] = requests(&d)[..] else { panic!() };
    assert_eq!(
        (start.name.as_str(), start.key.as_str(), start.deadline_ms),
        (UNIT_START, "1/gate/r/b/abc", 10_000)
    );
    let spec: serde_json::Value = serde_json::from_str(&start.input).unwrap();
    assert_eq!(spec["task"], NAME);
    assert_eq!(spec["key"], "1/gate/r/b/abc");
    let argv: Vec<&str> = spec["argv"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let (out, rc) = leg_paths("run-pin", 1, "gate", &j);
    assert_eq!(argv[..2], ["sh", "-c"]);
    assert_eq!(
        argv[3..],
        ["leg", out.as_str(), rc.as_str(), "gate.sh", "b", "r"]
    );
    let env: BTreeMap<&str, &str> = spec["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| (p[0].as_str().unwrap(), p[1].as_str().unwrap()))
        .collect();
    assert_eq!(env["SPIRA_GATE_LOCK_WAIT"], "5400");
    assert_eq!(
        (env["SPIRA_GATE_BEAD"], env["SPIRA_TOML"], env["HOME"]),
        ("b", "cfg", "h")
    );
    assert_eq!(d.carry.slots[1].state, State::Gating);
    assert!(spec.get("props").is_none());
}

#[test_id(to7vqwu)]
#[test]
fn a_leg_unit_is_read_by_the_unit_manager_as_the_start_it_asks_for_with_the_cpu_weight() {
    let j = job("r", "b", "abc");
    let mut config = config();
    config.cpu_weight = Some(40);
    let Effect::Request(start) = leg_start(&config, &[("A".into(), "1".into())], 0, "gate", &j)
    else {
        panic!()
    };
    let read: runtime::units::StartSpec = serde_json::from_str(&start.input).unwrap();
    assert_eq!(read.unit.task, NAME);
    assert_eq!(
        (read.unit.key.as_str(), read.unit.cwd.clone()),
        ("0/gate/r/b/abc", None)
    );
    assert_eq!(read.props.cpu_weight, Some(40));
    assert!(read.unit.env.contains(&("A".into(), "1".into())));
    let again = serde_json::to_string(&read).unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&again).unwrap(),
        serde_json::from_str::<serde_json::Value>(&start.input).unwrap()
    );
}

#[test_id(tivdc4c)]
#[test]
fn the_environment_a_claim_recorded_is_the_legs_and_is_dropped_from_the_carry_once_the_leg_is_asked_for(
) {
    let j = job("r", "b", "abc");
    let mut claimed = slot(State::Claimed, &j);
    claimed.env = vec![("PATH".into(), "rel/bin".into())];
    let carried = carry(vec![claimed]);
    let d = answer(&carried, TIP, &j, 0, Outcome::Succeeded("abc".into()));
    let Some(Effect::Request(start)) = d.effects.first() else {
        panic!("{:?}", d.effects)
    };
    assert!(start.input.contains("rel/bin"), "{}", start.input);
    assert_eq!(d.carry.slots[0].state, State::Gating);
    assert!(d.carry.slots[0].env.is_empty());
}

#[test_id(t7s0g4l)]
#[test]
fn a_tip_that_moved_or_is_gone_discards_the_claim() {
    let j = job("r", "b", "abc");
    let carried = carry(vec![slot(State::Claimed, &j)]);
    for body in ["def", "", "  \n"] {
        let d = answer(&carried, TIP, &j, 0, ok(body));
        let [discard] = requests(&d)[..] else {
            panic!()
        };
        assert_eq!(
            (discard.name.as_str(), discard.key.as_str()),
            (DISCARD, "0/r.b.abc")
        );
        assert_eq!(d.carry.slots[0].state, State::Dropped);
    }
    assert_eq!(check_tip(&j, None), TipCheck::Gone);
    assert_eq!(check_tip(&j, Some("def")), TipCheck::Moved);
    assert_eq!(check_tip(&j, Some("abc")), TipCheck::Proceed);
}

#[test_id(tk1n6xz)]
#[test]
fn a_failed_tip_read_leaves_the_slot_for_the_watchdog() {
    let j = job("r", "b", "abc");
    let carried = carry(vec![slot(State::Claimed, &j)]);
    let d = answer(&carried, TIP, &j, 0, failed());
    assert_eq!((d.effects, d.carry), (vec![], carried));
    assert_eq!(d.next_wake_ms, None);
}

#[test_id(teg9sla)]
#[test]
fn a_discard_frees_the_slot_whether_or_not_it_succeeded() {
    let j = job("r", "b", "abc");
    let carried = carry(vec![slot(State::Dropped, &j)]);
    for outcome in [ok("slot 0 dropped"), failed()] {
        let d = answer(&carried, DISCARD, &j, 0, outcome);
        assert_eq!(d.carry, carry(vec![Slot::default(); 2]));
    }
}

#[test_id(t8anfwx)]
#[test]
fn a_completed_filing_frees_the_slot_and_asks_to_be_woken_at_once_and_a_failed_one_keeps_it_for_the_retry(
) {
    let j = job("r", "b", "abc");
    let carried = carry(vec![slot(State::Filing, &j)]);
    let done = answer(&carried, COMPLETE, &j, 0, ok("r.b.abc → PASS"));
    assert_eq!(
        (done.carry, done.next_wake_ms),
        (carry(vec![Slot::default(); 2]), Some(NOW))
    );
    for outcome in [failed(), timed_out()] {
        let kept = answer(&carried, COMPLETE, &j, 0, outcome);
        assert_eq!((kept.carry, kept.next_wake_ms), (carried.clone(), None));
    }
}

#[test_id(ta70kof)]
#[test]
fn an_answer_for_a_job_the_slot_no_longer_holds_changes_nothing() {
    let held = job("r", "b", "abc");
    let other = job("r", "other", "zzz");
    let carried = carry(vec![slot(State::Claimed, &held)]);
    for name in [CLAIM, TIP, DISCARD, COMPLETE] {
        let d = answer(&carried, name, &other, 0, ok("x"));
        assert_eq!((d.effects, d.carry), (vec![], carried.clone()), "{name}");
    }
    let past = answer(&carried, CLAIM, &held, 5, ok("x"));
    assert_eq!((past.effects, past.carry), (vec![], carried));
}

#[test_id(tsvicb1)]
#[test]
fn an_answer_lost_at_a_restart_or_shadowed_is_left_to_the_watchdog() {
    let j = job("r", "b", "abc");
    let carried = carry(vec![slot(State::Claimed, &j)]);
    for name in [CLAIM, TIP, UNIT_START, OBSERVE, COMPLETE] {
        for outcome in [lost(), Outcome::Shadowed] {
            let d = answer(&carried, name, &j, 0, outcome);
            assert_eq!(
                (d.effects, d.carry, d.next_wake_ms),
                (vec![], carried.clone(), None),
                "{name}"
            );
        }
    }
}

fn started(j: &Job, outcome: Outcome, carried: &Carry) -> Decision<Carry> {
    turn(
        carried,
        Event::Answered {
            asked: Asked {
                name: UNIT_START.into(),
                input: serde_json::json!({"task": NAME, "key": leg_key(0, "gate", j)}).to_string(),
            },
            outcome,
        },
        NOW,
    )
}

#[test_id(t8vvb7f)]
#[test]
fn a_leg_start_that_succeeded_is_recorded_on_its_slot() {
    let j = job("r", "b", "abc");
    let d = started(&j, ok("started"), &carry(vec![slot(State::Gating, &j)]));
    assert!(d.carry.slots[0].leg_started);
    assert!(d.effects.is_empty());
}

#[test_id(trtca6x)]
#[test]
fn a_leg_start_that_was_refused_files_a_not_started_verdict_at_once() {
    let j = job("r", "b", "abc");
    for outcome in [failed(), timed_out()] {
        let d = started(&j, outcome, &carry(vec![slot(State::Gating, &j)]));
        assert_eq!(names(&d), [RETAIN_OUTPUT, COMPLETE]);
        let filing: Filing = serde_json::from_str(&requests(&d)[1].input).unwrap();
        assert_eq!(
            (filing.rc, filing.started_ms, filing.finished_ms),
            (Some(NOT_STARTED), 10, 10)
        );
        assert_eq!(filing.out_path, leg_paths("run-pin", 0, "gate", &j).0);
        assert_eq!(d.carry.slots[0].state, State::Filing);
        assert_eq!(d.next_wake_ms, None);
    }
}

#[test_id(tai3lwa)]
#[test]
fn a_leg_start_for_a_slot_not_gating_or_a_key_that_names_none_changes_nothing() {
    let j = job("r", "b", "abc");
    let carried = carry(vec![slot(State::Idle, &j)]);
    let d = started(&j, failed(), &carried);
    assert_eq!((d.effects, d.carry), (vec![], carried.clone()));
    let nameless = turn(
        &carried,
        Event::Answered {
            asked: Asked {
                name: UNIT_START.into(),
                input: "not json".into(),
            },
            outcome: ok("x"),
        },
        NOW,
    );
    assert_eq!((nameless.effects, nameless.carry), (vec![], carried));
}

#[test_id(to2w2ee)]
#[test]
fn a_leg_writes_under_its_slot_and_a_slot_is_read_back_from_its_unit_key() {
    let j = job("r", "b", "abc");
    let (out, rc) = leg_paths("run", 3, "gate", &j);
    assert!(
        out.starts_with("run/gate-worker/legs/3/gate-") && out.ends_with(".out"),
        "{out}"
    );
    assert_eq!(rc, out.replace(".out", ".rc"));
    assert_ne!(leg_paths("run", 3, "gate", &job("r", "b", "other")).0, out);
    assert_eq!(slot_of_leg(&leg_key(3, "gate", &j)), Some(3));
    assert_eq!(slot_of_leg("x/gate"), None);
    assert_eq!(conditions::fnv1a(&j.key()), runtime::event::fnv1a(&j.key()));
}

#[test_id(tev5hd8)]
#[test]
fn an_observe_that_failed_or_timed_out_asks_to_look_again_and_changes_nothing() {
    let carried = carry(vec![Slot::default()]);
    for outcome in [failed(), timed_out()] {
        let d = turn(
            &carried,
            Event::Answered {
                asked: Asked {
                    name: OBSERVE.into(),
                    input: String::new(),
                },
                outcome,
            },
            NOW,
        );
        assert_eq!(
            (d.effects, d.carry, d.next_wake_ms),
            (vec![], carried.clone(), None)
        );
    }
    let unreadable = turn(
        &carried,
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: ok("not a snapshot"),
        },
        NOW,
    );
    assert_eq!(
        (unreadable.effects, unreadable.next_wake_ms),
        (vec![], None)
    );
}

#[test_id(tb2o6qd)]
#[test]
fn an_unchanged_carry_is_handed_back_as_it_was_so_an_idle_pass_journals_nothing() {
    let carried = carry(vec![Slot::default()]);
    let wide = turn(
        &carried,
        Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome: ok(&serde_json::to_string(&snapshot(vec![])).unwrap()),
        },
        NOW,
    );
    assert_eq!(wide.carry, carried);
}

fn values(timeout: &str, lock: &str) -> Values {
    Values::of([
        ("SPIRA_GATE_TIMEOUT", timeout),
        ("SPIRA_GATE_LOCK_WAIT", lock),
        ("SPIRA_RUN", "r"),
        ("SPIRA_BUILD_CPU_WEIGHT", " 30 "),
        ("SPIRA_GATE_IO_SOME_AVG10_MAX", " 12.5 "),
        ("SPIRA_GATE_CPU_SOME_AVG10_MAX", " 70 "),
        ("SPIRA_GATE_MEM_AVAILABLE_MIN_MIB", " 2048 "),
    ])
}

#[test_id(t043lu7)]
#[test]
fn the_headroom_lines_and_the_lock_wait_folded_from_the_timeout_are_read_from_the_config() {
    let c = Decide::configure(&values("100", "")).unwrap();
    assert_eq!(
        (c.run_dir.as_str(), c.lock_wait, c.cpu_weight),
        ("r", 200, Some(30))
    );
    assert_eq!(
        (
            c.io_some_avg10_max,
            c.cpu_some_avg10_max,
            c.mem_available_min_mib
        ),
        (12.5, 70.0, 2048)
    );
    assert_eq!(
        Decide::configure(&values("100", "900")).unwrap().lock_wait,
        900
    );
    assert_eq!(
        Decide::configure(&values("100", "30")).unwrap().lock_wait,
        200
    );
    assert_eq!(
        Decide::configure(&values("x", "")).unwrap().lock_wait,
        5_400
    );
    assert!(Decide::configure(&Values::of([("SPIRA_GATE_TIMEOUT", "1")])).is_err());
    assert_eq!(lock_wait(Some("100"), None), 200);
    assert_eq!(lock_wait(None, None), 5400);
    assert_eq!(gate_timeout(Some("0")), 2700);
}

#[test_id(t0e6gnp)]
#[test]
fn a_carry_is_kept_as_one_row_per_slot_in_use_and_the_width_and_reads_back_whole() {
    let j = job("r", "b", "t");
    let carried = carry(vec![
        Slot::default(),
        gating(&j),
        Slot::default(),
        Slot::default(),
    ]);
    let body = serde_json::to_string(&carried).unwrap();
    let rows = split_slots(&body);
    assert_eq!(rows.keys().collect::<Vec<_>>(), ["slot/0001", "width"]);
    assert_eq!(rows["width"], "4");
    assert_eq!(
        serde_json::from_str::<Carry>(&join_slots(&rows)).unwrap(),
        carried
    );
    assert_eq!(
        serde_json::from_str::<Carry>(&join_slots(&BTreeMap::new())).unwrap(),
        Carry::default()
    );
    let old_slot = r#"{"state":"gating","job":{"repo":"r","branch":"b","tip":"t","bead":"b","fix":false,"priority":0,"enqueued_ms":0},"started_ms":10,"leg_started":true}"#;
    let old = [
        ("slot/0000".to_string(), old_slot.to_string()),
        ("width".into(), "2".into()),
    ]
    .into();
    let read: Carry = serde_json::from_str(&join_slots(&old)).unwrap();
    assert_eq!(
        (
            read.slots.len(),
            read.slots[0].state,
            read.slots[0].leg_started
        ),
        (2, State::Gating, true)
    );
    assert!(read.slots[0].env.is_empty());
}

#[test_id(tht8jfm)]
#[test]
fn the_decider_declares_no_fact_hears_a_units_end_and_waits_the_cadence_between_passes() {
    assert!(Decide::default().declares().is_empty());
    assert_eq!(Decide::HEARS, [UNIT_RAN]);
    assert_eq!(Decide::min_gap_ms(&config()), CADENCE_MS);
}

fn moved(bead: &str, from: &str, to: &str) -> String {
    let payload = serde_json::json!({"state": to, "from": from, "actor": "a", "at": 1}).to_string();
    format!(
        "topic:{}",
        serde_json::json!({"topic": format!("bead/{bead}/state"), "payload": payload})
    )
}

fn woke_hearing(carried: &Carry, delivered: &[String], now: u64) -> Decision<Carry> {
    let facts = Facts::default();
    Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: now,
        facts: Ok(&facts),
        delivered,
        carried,
        config: &config(),
    })
}

fn withdrawals(d: &Decision<Carry>) -> Vec<String> {
    requests(d)
        .iter()
        .filter(|r| r.name == WITHDRAW)
        .map(|r| r.key.clone())
        .collect()
}

#[test_id(t7tokhl)]
#[test]
fn a_bead_heard_leaving_submitted_for_rework_is_asked_to_withdraw_its_gate_and_owed_until_it_has() {
    let d = woke_hearing(&carry(vec![]), &[moved("sp-a", "SUBMITTED", "REWORK")], NOW);
    assert_eq!(withdrawals(&d), ["sp-a"]);
    assert!(d
        .effects
        .iter()
        .any(|e| matches!(e, Effect::Probe(r) if r.name == OBSERVE)));
    assert!(d.carry.owed.contains("sp-a"));

    let done = turn(
        &d.carry,
        Event::Answered {
            asked: Asked {
                name: WITHDRAW.into(),
                input: "sp-a".into(),
            },
            outcome: ok("dropped"),
        },
        NOW,
    );
    assert!(done.carry.owed.is_empty());
}

#[test_id(t4s0kkz)]
#[test]
fn a_refused_withdrawal_stays_owed_and_is_asked_again_at_the_next_wake() {
    let owed = Carry {
        owed: ["sp-a".to_string()].into(),
        ..carry(vec![])
    };
    let refused = turn(
        &owed,
        Event::Answered {
            asked: Asked {
                name: WITHDRAW.into(),
                input: "sp-a".into(),
            },
            outcome: failed(),
        },
        NOW,
    );
    assert!(refused.carry.owed.contains("sp-a"));
    assert_eq!(refused.next_wake_ms, None);
    let again = woke_hearing(&refused.carry, &[], NOW + CADENCE_MS);
    assert_eq!(withdrawals(&again), ["sp-a"]);
}

#[test_id(tbh21bb)]
#[test]
fn only_a_move_from_submitted_to_rework_on_a_bead_state_topic_withdraws() {
    for (from, to) in [
        ("WORKING", "REWORK"),
        ("SUBMITTED", "CERTIFIED"),
        ("REWORK", "SUBMITTED"),
    ] {
        let d = woke_hearing(&carry(vec![]), &[moved("sp-a", from, to)], NOW);
        assert!(withdrawals(&d).is_empty(), "{from} -> {to}");
        assert!(d.carry.owed.is_empty(), "{from} -> {to}");
    }
    let other = format!(
        "topic:{}",
        serde_json::json!({"topic": "gate/r/sp-a", "payload": r#"{"state":"REWORK","from":"SUBMITTED"}"#})
    );
    let d = woke_hearing(&carry(vec![]), &[other], NOW);
    assert!(withdrawals(&d).is_empty());
    assert!(Decide::TOPICS.contains(&"bead/+/state"));
}

#[test_id(ttuamha)]
#[test]
fn what_is_owed_is_kept_as_its_own_row_and_reads_back_whole() {
    let carried = Carry {
        owed: ["sp-a".to_string(), "sp-b".to_string()].into(),
        ..carry(vec![gating(&job("r", "b", "t"))])
    };
    let rows = split_slots(&serde_json::to_string(&carried).unwrap());
    assert!(rows.contains_key("owed"));
    assert_eq!(
        serde_json::from_str::<Carry>(&join_slots(&rows)).unwrap(),
        carried
    );
}

#[test_id(tomkvw0)]
#[test]
fn a_further_gate_waits_while_cpu_or_io_pressure_is_above_its_line_or_memory_is_under_its_floor() {
    let (a, b) = (job("r", "a", "1"), job("r", "b", "2"));
    let busy = carry(vec![gating(&a), Slot::default()]);
    let held = |mutate: fn(&mut Snapshot)| {
        let mut snap = snapshot(vec![b.clone()]);
        mutate(&mut snap);
        names(&observed(&busy, &snap)).is_empty()
    };
    assert!(held(|s| s.io_some_avg10 = Some(20.1)));
    assert!(held(|s| s.cpu_some_avg10 = Some(80.1)));
    assert!(held(|s| s.mem_available_mib = Some(1023)));
    assert!(!held(|s| {
        s.io_some_avg10 = Some(20.0);
        s.cpu_some_avg10 = Some(80.0);
        s.mem_available_mib = Some(1024);
    }));
    assert!(!held(|_| {}));
}

#[test_id(thvbtcz)]
#[test]
fn the_hold_on_a_further_gate_is_the_same_whichever_repository_runs_or_waits() {
    let mut snap = snapshot(vec![job("deck", "b", "2")]);
    snap.io_some_avg10 = Some(95.0);
    for running in ["spira", "deck", "other"] {
        let busy = carry(vec![gating(&job(running, "a", "1")), Slot::default()]);
        assert!(names(&observed(&busy, &snap)).is_empty(), "{running}");
    }
    let idle = carry(vec![Slot::default(), Slot::default()]);
    assert_eq!(names(&observed(&idle, &snap)), [CLAIM]);
    snap.io_some_avg10 = Some(5.0);
    let long = carry(vec![gating(&job("spira", "a", "1")), Slot::default()]);
    assert_eq!(requests(&observed(&long, &snap))[0].key, "deck.b.2");
}

#[test_id(ttlqvlr)]
#[test]
fn a_first_gate_is_held_by_a_reading_over_its_line_only_while_a_host_round_is_open() {
    let cfg = config();
    let mut snap = snapshot(vec![]);
    snap.io_some_avg10 = Some(99.0);
    assert!(admits_gate(0, &snap, &cfg));
    assert!(!admits_gate(1, &snap, &cfg));
    snap.io_some_avg10 = None;
    assert!(admits_gate(1, &snap, &cfg));

    let owned = Job {
        gate_owned: true,
        ..job("a", "x", "1")
    };
    let others = job("b", "y", "2");
    for waiting in [owned, others] {
        let mut snap = snapshot(vec![waiting.clone()]);
        snap.host_round_open = true;
        snap.host_round_repo = Some("a".into());
        snap.io_some_avg10 = Some(74.0);
        let idle = carry(vec![Slot::default()]);
        assert!(names(&observed(&idle, &snap)).is_empty(), "{}", waiting.key());
        snap.io_some_avg10 = Some(20.0);
        assert_eq!(requests(&observed(&idle, &snap))[0].key, waiting.key());
    }
}

fn express(branch: &str) -> Job {
    Job {
        express: true,
        ..job("r", branch, "2")
    }
}

#[test_id(t291aqq)]
#[test]
fn a_round_taking_the_host_cancels_the_running_non_express_gate_and_leaves_the_express_one() {
    let (plain, urgent) = (
        Job {
            fix: true,
            ..job("r", "a", "1")
        },
        express("b"),
    );
    let carried = carry(vec![gating(&plain), gating(&urgent)]);
    let running = Leg {
        running: true,
        ..Leg::default()
    };
    let mut snap = snapshot(vec![]);
    snap.legs.insert(0, running.clone());
    snap.legs.insert(1, running);
    assert!(names(&observed(&carried, &snap)).is_empty());
    snap.host_round_open = true;
    let d = observed(&carried, &snap);
    let [cancel] = requests(&d)[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (cancel.name.as_str(), cancel.input.as_str()),
        (CANCEL, slot_input(0, &plain).as_str())
    );
    assert_eq!(d.carry, carried);
    assert_eq!(d.next_wake_ms, Some(NOW + CADENCE_MS));
}

#[test_id(tlkqjlh)]
#[test]
fn a_round_taking_the_host_returns_a_claimed_job_to_the_queue_before_its_leg_starts() {
    let plain = job("r", "a", "1");
    let carried = carry(vec![slot(State::Claimed, &plain)]);
    let mut snap = snapshot(vec![]);
    snap.host_round_open = true;
    let d = observed(&carried, &snap);
    let [back] = requests(&d)[..] else {
        panic!("{:?}", d.effects)
    };
    assert_eq!(
        (back.name.as_str(), back.input.as_str()),
        (RETURN, slot_input(0, &plain).as_str())
    );
    let late = answer(&d.carry, TIP, &plain, 0, ok("1"));
    assert!(late.effects.is_empty(), "{:?}", late.effects);

    snap.host_round_open = false;
    assert!(names(&observed(&carried, &snap)).is_empty());
    let express_claim = carry(vec![slot(State::Claimed, &express("b"))]);
    snap.host_round_open = true;
    assert!(names(&observed(&express_claim, &snap)).is_empty());
}

#[test_id(t9c2pkb)]
#[test]
fn a_leg_asked_to_start_as_the_round_takes_the_host_is_cancelled_until_it_ends() {
    let plain = job("r", "a", "1");
    let carried = carry(vec![slot(State::Gating, &plain)]);
    let mut snap = snapshot(vec![]);
    assert!(names(&observed(&carried, &snap)).is_empty());
    snap.host_round_open = true;
    let d = observed(&carried, &snap);
    assert_eq!(names(&d), [CANCEL]);
    let up = started(&plain, ok("started"), &d.carry);
    let running = Leg {
        running: true,
        ..Leg::default()
    };
    assert_eq!(
        names(&observed(&up.carry, &with_leg(snap.clone(), running))),
        [CANCEL]
    );
    let ended = observed(&up.carry, &with_leg(snap, leg(Some(75), "NO_VERDICT")));
    assert_eq!(names(&ended), [RETAIN_OUTPUT, COMPLETE]);
}

const MIN: u64 = 60_000;
const LEG: u64 = 11 * MIN;
const ROUND: u64 = 12 * MIN;
const GAP: u64 = 5 * MIN;

fn queued_job(bead: &str, gate_owned: bool, priority: u8, enqueued_ms: u64) -> Job {
    serde_json::from_value(serde_json::json!({
        "repo": "r", "branch": bead, "tip": bead, "bead": bead, "fix": false,
        "priority": priority, "enqueued_ms": enqueued_ms, "gate_owned": gate_owned,
    }))
    .unwrap()
}

/// The queue and legs behind the decider, on a simulated clock.
#[derive(Default)]
struct Host {
    now: u64,
    round_open: bool,
    io: Option<f64>,
    carried: Carry,
    inbox: Vec<Job>,
    claimed: BTreeMap<usize, Job>,
    /// Each slot's leg: when it started and whether it was asked to give up the host.
    legs: BTreeMap<usize, (u64, bool)>,
    claims: Vec<(String, bool)>,
    cancels: Vec<String>,
    filed: BTreeMap<String, u64>,
}

impl Host {
    fn new() -> Host {
        Host {
            carried: carry(vec![Slot::default(); 2]),
            ..Host::default()
        }
    }

    fn running(&self, slot: usize) -> bool {
        self.legs
            .get(&slot)
            .is_some_and(|(at, cancelled)| !cancelled && self.now < at + LEG)
    }

    fn step(&mut self) {
        let mut snap = snapshot(self.inbox.clone());
        snap.host_round_open = self.round_open;
        snap.io_some_avg10 = self.io;
        snap.claimed = self
            .claimed
            .iter()
            .map(|(i, j)| (*i, vec![j.clone()]))
            .collect();
        for (i, (_, cancelled)) in &self.legs {
            let ended = match cancelled {
                true => leg(Some(75), "NO_VERDICT"),
                false => leg(Some(0), "PASS"),
            };
            let found = match self.running(*i) {
                true => Leg {
                    running: true,
                    ..Leg::default()
                },
                false => ended,
            };
            snap.legs.insert(*i, found);
        }
        let d = observed_at(&self.carried, &snap, self.now);
        self.apply(d);
    }

    fn apply(&mut self, d: Decision<Carry>) {
        self.carried = d.carry.clone();
        for r in requests(&d) {
            let asked = |name: &str| Asked {
                name: name.into(),
                input: r.input.clone(),
            };
            let reply = match r.name.as_str() {
                CLAIM => {
                    let sj: SlotJob = serde_json::from_str(&r.input).unwrap();
                    self.claims.push((sj.job.bead.clone(), self.round_open));
                    self.inbox.retain(|j| j.key() != sj.job.key());
                    self.claimed.insert(sj.slot, sj.job);
                    Some(ok("claimed"))
                }
                TIP => {
                    let sj: SlotJob = serde_json::from_str(&r.input).unwrap();
                    Some(ok(&sj.job.tip))
                }
                UNIT_START => {
                    let start: UnitKey = serde_json::from_str(&r.input).unwrap();
                    self.legs
                        .insert(slot_of_leg(&start.key).unwrap(), (self.now, false));
                    Some(ok("started"))
                }
                CANCEL => {
                    let sj: SlotJob = serde_json::from_str(&r.input).unwrap();
                    self.cancels.push(sj.job.bead);
                    if let Some(leg) = self.legs.get_mut(&sj.slot) {
                        leg.1 = true;
                    }
                    None
                }
                RETURN => {
                    let sj: SlotJob = serde_json::from_str(&r.input).unwrap();
                    self.claimed.remove(&sj.slot);
                    self.inbox.push(sj.job);
                    None
                }
                COMPLETE => {
                    let f: Filing = serde_json::from_str(&r.input).unwrap();
                    let cancelled = self.legs.remove(&f.slot).is_some_and(|l| l.1);
                    self.claimed.remove(&f.slot);
                    if cancelled {
                        self.inbox.push(f.job);
                    } else {
                        self.filed.insert(f.job.bead, self.now);
                    }
                    Some(ok("filed"))
                }
                RETAIN_OUTPUT => None,
                other => panic!("{other}"),
            };
            if let Some(outcome) = reply {
                let event = Event::Answered {
                    asked: asked(&r.name),
                    outcome,
                };
                let next = turn(&self.carried, event, self.now);
                self.apply(next);
            }
        }
    }
}

#[test_id(t7b07pt)]
#[test]
fn a_gate_owned_job_is_gated_to_a_verdict_while_host_rounds_reopen_before_a_leg_can_end() {
    let cycle = GAP + ROUND;
    for arrives in (0..cycle).step_by(MIN as usize) {
        let mut host = Host::new();
        host.inbox = vec![
            queued_job("older-1", false, 1, 1),
            queued_job("older-2", false, 1, 2),
        ];
        for now in (0..6 * cycle).step_by(CADENCE_MS as usize) {
            host.now = now;
            host.round_open = now % cycle >= GAP;
            if now == arrives {
                host.inbox.push(queued_job("owned-1", true, 3, arrives));
                host.inbox.push(queued_job("owned-2", true, 3, arrives + 1));
            }
            host.step();
        }
        for owned in ["owned-1", "owned-2"] {
            let filed = host.filed.get(owned).copied();
            assert!(
                filed.is_some_and(|at| at <= arrives + LEG + ROUND),
                "arriving at {arrives}: {owned} filed at {filed:?}"
            );
            assert!(!host.cancels.iter().any(|b| b == owned), "{owned}");
        }
        assert!(
            host.claims
                .iter()
                .all(|(bead, open)| !open || bead.starts_with("owned")),
            "arriving at {arrives}: {:?}",
            host.claims
        );
        assert!(!host.filed.keys().any(|b| b.starts_with("older")));
        if arrives > 0 {
            for older in ["older-1", "older-2"] {
                assert!(host.cancels.iter().any(|b| b == older), "{older}");
            }
        }
    }
}

#[test_id(t75luv5)]
#[test]
fn a_gate_owned_job_is_taken_ahead_of_an_older_backlog_when_no_round_holds_the_host() {
    let mut host = Host::new();
    host.inbox = (1..=4)
        .map(|n| queued_job(&format!("older-{n}"), false, 1, n))
        .collect();
    let arrives = MIN;
    for now in (0..=arrives + LEG + ROUND).step_by(CADENCE_MS as usize) {
        host.now = now;
        if now == arrives {
            host.inbox.push(queued_job("owned", true, 3, arrives));
        }
        host.step();
    }
    assert!(host.filed.contains_key("owned"), "{:?}", host.filed);
}

/// Keeps two gate-owned priority-1 jobs waiting, so the queue never runs out of them.
fn feed_gate_owned(host: &mut Host, next: &mut u64) {
    while host.inbox.iter().filter(|j| j.gate_owned).count() < 2 {
        *next += 1;
        host.inbox.push(queued_job(
            &format!("owned-{next}"),
            true,
            1,
            host.now + *next,
        ));
    }
}

fn claims_ahead_of(host: &Host, bead: &str) -> Option<usize> {
    host.claims.iter().position(|(b, _)| b == bead)
}

#[test_id(tgc9itk)]
#[test]
fn a_forge_lane_job_behind_a_gate_owned_stream_is_claimed_within_the_count_while_a_round_holds_the_host(
) {
    let forge: Job = serde_json::from_value(serde_json::json!({
        "repo": "deck", "branch": "forge", "tip": "forge", "bead": "forge", "fix": false,
        "priority": 3, "enqueued_ms": 1, "rounds_off_host": true,
    }))
    .unwrap();
    let mut host = Host::new();
    host.inbox = vec![forge];
    host.round_open = true;
    let mut next = 0;
    for now in (0..8 * LEG).step_by(CADENCE_MS as usize) {
        host.now = now;
        let gating = (0..2).any(|slot| host.running(slot));
        host.io = Some(if gating { 95.0 } else { 5.0 });
        feed_gate_owned(&mut host, &mut next);
        host.step();
    }
    let ahead = claims_ahead_of(&host, "forge");
    assert!(
        ahead.is_some_and(|n| n <= MAX_CLAIMS_AHEAD as usize),
        "claims ahead: {ahead:?} in {:?}",
        host.claims
    );
    assert!(host.filed.contains_key("forge"), "{:?}", host.filed);
    assert!(
        !host.cancels.iter().any(|b| b == "forge"),
        "{:?}",
        host.cancels
    );
}

#[test_id(tcyopqu)]
#[test]
fn a_spira_job_behind_a_gate_owned_stream_is_claimed_within_the_count_in_a_gap_between_rounds() {
    let cycle = GAP + ROUND;
    for arrives in (0..cycle).step_by(MIN as usize) {
        let mut host = Host::new();
        let mut next = 0;
        let mut ahead_at_arrival = None;
        for now in (0..arrives + 6 * cycle).step_by(CADENCE_MS as usize) {
            host.now = now;
            host.round_open = now % cycle >= GAP;
            feed_gate_owned(&mut host, &mut next);
            if now == arrives {
                host.inbox.push(queued_job("plain", false, 3, arrives));
                ahead_at_arrival = Some(host.claims.len());
            }
            host.step();
        }
        let ahead = claims_ahead_of(&host, "plain")
            .zip(ahead_at_arrival)
            .map(|(at, before)| at - before);
        assert!(
            ahead.is_some_and(|n| n <= MAX_CLAIMS_AHEAD as usize),
            "arriving at {arrives}: claims ahead {ahead:?} in {:?}",
            host.claims
        );
        assert!(
            host.claims
                .iter()
                .all(|(bead, open)| !open || bead != "plain"),
            "arriving at {arrives}: {:?}",
            host.claims
        );
    }
}

#[test_id(tbyfh6p)]
#[test]
fn an_overdue_job_a_round_holds_back_blocks_the_host_jobs_but_not_fix_express_or_off_host_ones() {
    let waiting = |branch: &str, enqueued_ms: u64| Job {
        enqueued_ms,
        ..job("r", branch, "1")
    };
    let held = waiting("held", 1);
    let owned = Job {
        gate_owned: true,
        ..waiting("owned", 2)
    };
    let off_host = Job {
        rounds_off_host: true,
        ..waiting("off", 3)
    };
    let express = Job {
        express: true,
        ..waiting("express", 4)
    };
    let mut snap = snapshot(vec![held.clone(), owned.clone()]);
    snap.host_round_open = true;
    snap.passed.insert(held.key(), MAX_CLAIMS_AHEAD - 1);
    assert_eq!(pick(&snap), Some(owned.clone()));
    snap.passed.insert(held.key(), MAX_CLAIMS_AHEAD);
    assert_eq!(pick(&snap), None);
    for exempt in [off_host, express] {
        snap.inbox = vec![held.clone(), owned.clone(), exempt.clone()];
        assert_eq!(pick(&snap), Some(exempt));
    }
    snap.host_round_open = false;
    snap.inbox = vec![owned, held.clone()];
    assert_eq!(pick(&snap), Some(held));
}

#[test_id(th0c1xy)]
#[test]
fn each_claim_counts_against_the_jobs_left_waiting_and_the_count_is_kept_as_its_own_row() {
    let (first, second) = (job("r", "a", "1"), job("r", "b", "2"));
    let d = observed(
        &carry(vec![Slot::default()]),
        &snapshot(vec![first.clone(), second.clone()]),
    );
    assert_eq!(d.carry.passed, [(second.key(), 1)].into());
    let rows = split_slots(&serde_json::to_string(&d.carry).unwrap());
    assert!(rows.contains_key("passed"));
    assert_eq!(
        serde_json::from_str::<Carry>(&join_slots(&rows)).unwrap(),
        d.carry
    );
    let gone = observed(&d.carry, &snapshot(vec![]));
    assert!(gone.carry.passed.is_empty());
}

#[test_id(ta5k86y)]
#[test]
fn a_gate_owned_job_arriving_behind_overdue_jobs_a_round_holds_back_waits_for_them_and_is_claimed()
{
    let cycle = GAP + ROUND;
    let arrives = 2 * cycle + GAP + MIN;
    let mut host = Host::new();
    host.inbox = (0..8)
        .map(|n| queued_job(&format!("plain-{n}"), false, 3, n))
        .collect();
    let mut claims_at_arrival = 0;
    for now in (0..arrives + 8 * cycle).step_by(CADENCE_MS as usize) {
        host.now = now;
        host.round_open = now % cycle >= GAP;
        if now == arrives {
            host.inbox.push(queued_job("owned", true, 1, arrives));
            claims_at_arrival = host.claims.len();
        }
        host.step();
    }
    let ahead = claims_ahead_of(&host, "owned").map(|at| at - claims_at_arrival);
    assert!(
        ahead.is_some_and(|n| n <= 8 + MAX_CLAIMS_AHEAD as usize),
        "claims ahead: {ahead:?} in {:?}",
        host.claims
    );
    assert!(host.filed.contains_key("owned"), "{:?}", host.filed);
}
