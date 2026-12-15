use super::*;

#[test_id(tvm4vt4)]
#[test]
fn eject_member_of_a_round_whose_pass_is_running_refuses_with_its_exit_and_changes_nothing() {
    let r = Rig::new();
    open_round(&r);
    let send = |expect: BatchState, kind: BatchEventKind| {
        let (_, rec) = r.s.batch("b-1").unwrap().unwrap();
        let ev = BatchEvent {
            expect,
            version: rec.value.row.version,
            kind,
            actor: "test".into(),
        };
        r.s.batch_event_with("b-1", &ev, AT + 10, &r.req(), None)
            .unwrap();
    };
    send(
        BatchState::Open,
        BatchEventKind::PassStarted {
            n: 1,
            head: "h1".into(),
        },
    );
    let (_, before) = r.s.batch("b-1").unwrap().unwrap();
    let ev = BatchEvent {
        expect: BatchState::CiRunning,
        version: before.value.row.version,
        kind: BatchEventKind::Eject {
            bead_id: "sp-a".into(),
            reason: "red".into(),
            known_red: false,
        },
        actor: "concierge".into(),
    };
    let (p, _) =
        r.s.plan_eject("b-1", "sp-a", &ev, AT + 20, &r.req())
            .unwrap();
    let Planned::Ran(Ran::Refused {
        refusal: lifecycle::Refusal::PassRunning { exit, .. },
        ..
    }) = p
    else {
        panic!("a running pass refuses the eject");
    };
    assert!(
        exit.contains("round abandon") && exit.contains("--red"),
        "{exit}"
    );
    let (_, after) = r.s.batch("b-1").unwrap().unwrap();
    assert_eq!(after.value.row, before.value.row);
    assert_eq!(r.state("sp-a"), BeadState::InDelivery);
}

#[test_id(tk8vd2p)]
#[test]
fn a_known_red_eject_on_a_running_pass_lets_the_next_pass_start_and_refuses_the_stopped_pass() {
    let r = Rig::new();
    open_round(&r);
    let send = |expect: BatchState, kind: BatchEventKind| {
        let (_, rec) = r.s.batch("b-1").unwrap().unwrap();
        let ev = BatchEvent {
            expect,
            version: rec.value.row.version,
            kind,
            actor: "test".into(),
        };
        r.s.batch_event_with("b-1", &ev, AT + 10, &r.req(), None)
            .unwrap()
    };
    send(
        BatchState::Open,
        BatchEventKind::PassStarted {
            n: 1,
            head: "h1".into(),
        },
    );
    let (_, rec) = r.s.batch("b-1").unwrap().unwrap();
    let ev = BatchEvent {
        expect: BatchState::CiRunning,
        version: rec.value.row.version,
        kind: BatchEventKind::Eject {
            bead_id: "sp-a".into(),
            reason: "red at its tip".into(),
            known_red: true,
        },
        actor: "concierge".into(),
    };
    let (p, _) =
        r.s.plan_eject("b-1", "sp-a", &ev, AT + 20, &r.req())
            .unwrap();
    r.s.run_planned(p, &r.req(), "eject").unwrap();
    assert_eq!(r.state("sp-a"), BeadState::Certified);
    let (_, after) = r.s.batch("b-1").unwrap().unwrap();
    let late = BatchEvent {
        expect: after.value.row.state,
        version: after.value.row.version,
        kind: BatchEventKind::PassRed {
            n: 1,
            red_suites: vec![],
            suites_s: 1,
            build_s: 1,
            runner: None,
        },
        actor: "test".into(),
    };
    r.s.batch_event_with("b-1", &late, AT + 30, &r.req(), None)
        .unwrap();
    let (_, unchanged) = r.s.batch("b-1").unwrap().unwrap();
    assert_eq!(unchanged.value.row, after.value.row);
    send(
        BatchState::Open,
        BatchEventKind::PassStarted {
            n: 2,
            head: "h2".into(),
        },
    );
    let (_, next) = r.s.batch("b-1").unwrap().unwrap();
    assert_eq!(
        (next.value.row.state, next.value.row.pass),
        (BatchState::CiRunning, 2)
    );
}

#[test_id(tz6rn1w)]
#[test]
fn the_eject_member_verb_takes_known_red_only_from_its_flag_on_a_running_pass() {
    let r = Rig::new();
    open_round(&r);
    let (_, rec) = r.s.batch("b-1").unwrap().unwrap();
    let started = BatchEvent {
        expect: BatchState::Open,
        version: rec.value.row.version,
        kind: BatchEventKind::PassStarted {
            n: 1,
            head: "h1".into(),
        },
        actor: "test".into(),
    };
    r.s.batch_event_with("b-1", &started, AT + 10, &r.req(), None)
        .unwrap();
    let eject = |flag: &[&str]| {
        let (_, rec) = r.s.batch("b-1").unwrap().unwrap();
        let version = rec.value.row.version.to_string();
        let mut args = vec![
            "eject-member",
            "b-1",
            "--bead-id",
            "sp-a",
            "--expect",
            "CI_RUNNING",
            "--version",
            &version,
            "--actor",
            "queue",
            "--reason",
            "red",
        ];
        args.extend_from_slice(flag);
        r.lc(&args)
    };
    let (code, out) = eject(&[]);
    assert_ne!(code, 0, "{out}");
    assert!(out.contains("PassRunning"), "{out}");
    assert_eq!(r.state("sp-a"), BeadState::InDelivery);
    let (code, out) = eject(&["--known-red"]);
    assert_eq!(code, 0, "{out}");
    assert_eq!(r.state("sp-a"), BeadState::Certified);
}

pub(super) fn eject_prerequisite(r: &Rig) -> (i32, String) {
    let (_, rec) = r.s.batch("b-1").unwrap().unwrap();
    r.lc(&[
        "eject-member",
        "b-1",
        "--bead-id",
        "sp-a",
        "--expect",
        "OPEN",
        "--version",
        &rec.value.row.version.to_string(),
        "--actor",
        "concierge",
        "--reason",
        "red",
    ])
}

fn put_range(r: &Rig, tip: &str, commits: &[&str]) {
    let commits: Vec<String> = commits.iter().map(|c| c.to_string()).collect();
    r.s.put_git_fact_range("spira", "B", tip, &commits, &r.req())
        .unwrap();
}

#[test_id(tgnlxmt)]
#[test]
fn ejecting_a_member_withdraws_the_member_whose_recorded_range_contains_its_own_and_runs_no_git() {
    let r = Rig::new();
    r.certified("sp-a", T1);
    r.certified("sp-b", T2);
    let p = r.s.plan_cut(&r.cut_spec(&two())).unwrap();
    r.s.run_planned(p, &r.req(), "cut").unwrap();
    put_range(&r, T1, &["c1"]);
    put_range(&r, T2, &["c1", "c2"]);
    let recorder = std::sync::Arc::new(state_store::phases::Recorder::default());
    state_store::phases::track(recorder.clone());
    let (code, out) = eject_prerequisite(&r);
    state_store::phases::untrack();
    assert_eq!(code, 0, "{out}");
    assert_eq!(recorder.snapshot().children, 0);
    assert_eq!(
        r.state("sp-b"),
        BeadState::Rework,
        "sp-b followed sp-a out of the round"
    );
}

#[test_id(tg29939)]
#[test]
fn ejecting_a_member_withdraws_nothing_by_containment_when_no_range_was_recorded() {
    let r = Rig::new();
    r.certified("sp-a", T1);
    r.certified("sp-b", T2);
    let p = r.s.plan_cut(&r.cut_spec(&two())).unwrap();
    r.s.run_planned(p, &r.req(), "cut").unwrap();
    let (code, out) = eject_prerequisite(&r);
    assert_eq!(code, 0, "{out}");
    assert_eq!(
        r.s.delivery("sp-b").unwrap().unwrap().value.state,
        DeliveryState::Batched
    );
    assert_eq!(r.state("sp-b"), BeadState::InDelivery);
}
