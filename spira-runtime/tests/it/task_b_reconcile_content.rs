//! T1–T6 for `content.close`, from the Acceptance section of
//! `wiki/projects/spira/designs/tasks/reconcile-content.md`. Red until the task is ported.

use std::collections::BTreeMap;

use spira_runtime::tasks::b::kit::{names, testing as t, Input};
use spira_runtime::tasks::b::reconcile_content::{
    self as task, Carry, Close, Pass, Phase, ReconcileContent as H, Snapshot,
};

const SET: &[(&str, &str)] = &[(task::CADENCE_KEY, "600"), (task::FULL_PASS_KEY, "21600")];
const TICK: u64 = 600_000;

fn close(id: &str, why: &str) -> Close {
    Close {
        id: id.into(),
        why: why.into(),
        reason: format!("lifecycle {why}"),
    }
}

/// Every record non-terminal, no closed asks, no complete epics.
fn idle() -> Snapshot {
    Snapshot {
        pass: Pass::Full,
        through_seq: Some(40),
        ..Snapshot::default()
    }
}

fn json(s: &Snapshot) -> String {
    serde_json::to_string(s).unwrap()
}

#[test_id(tkusxr6)]
#[test]
fn t1_registered_boots_and_arms_a_10min_tick() {
    t::t1_registered_and_boots::<H>(SET, TICK);
}

#[test_id(tikvys7)]
#[test]
fn t2_nothing_to_close_journals_nothing() {
    t::t2_silent::<H>(SET, &json(&idle()));
}

#[test_id(t9m7x3c)]
#[test]
fn t3_a_bead_goes_open_close_requested_closed_and_a_second_close_is_refused_by_name() {
    let h = t::handler::<H>(SET);
    let pending = Carry {
        through_seq: Some(40),
        pending: vec![close("sp-a", "LANDED")],
        ..Carry::default()
    };
    let (c, acts) = task::decide(
        &h.cfg,
        &pending,
        &Input::Outcome {
            effect: task::SKEW_CHECK.into(),
            ok: true,
            body: "ok".into(),
        },
        TICK,
    )
    .unwrap();
    assert_eq!(
        (c.beads.get("sp-a").copied(), names(&acts)),
        (Some(Phase::CloseRequested), vec![task::CLOSE])
    );
    let (c, _) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::CLOSE.into(),
            ok: true,
            body: "sp-a".into(),
        },
        TICK,
    )
    .unwrap();
    assert_eq!(c.beads.get("sp-a"), Some(&Phase::Closed));
    let closed = Carry {
        beads: BTreeMap::from([("sp-a".to_string(), Phase::Closed)]),
        pending: vec![close("sp-a", "LANDED")],
        ..Carry::default()
    };
    let refused = task::decide(
        &h.cfg,
        &closed,
        &Input::Outcome {
            effect: task::SKEW_CHECK.into(),
            ok: true,
            body: "ok".into(),
        },
        TICK,
    )
    .unwrap_err();
    assert!(
        refused.contains("closed") && refused.contains("sp-a"),
        "{refused}"
    );
    let (later, _) = task::decide(
        &h.cfg,
        &Carry {
            through_seq: Some(40),
            ..Carry::default()
        },
        &Input::Observed(Snapshot {
            pass: Pass::Since,
            through_seq: Some(52),
            ..Snapshot::default()
        }),
        TICK,
    )
    .unwrap();
    assert!(later.through_seq >= Some(40), "the carried seq is monotone");
}

#[test_id(t962jp4)]
#[test]
fn t4_its_effects_are_runnable_and_the_module_spawns_nothing() {
    let sim = sim::doubles::service().names();
    t::t4_runnable::<H>(
        include_str!("../../src/tasks/b/reconcile_content.rs"),
        &sim.iter().map(String::as_str).collect::<Vec<_>>(),
    );
}

#[test_id(tbfbg2i)]
#[test]
fn t5_terminal_records_and_complete_epics_close_behind_the_skew_gate() {
    let h = t::handler::<H>(SET);
    let snap = Snapshot {
        pass: Pass::Full,
        through_seq: Some(41),
        work: vec![close("sp-a", "LANDED"), close("sp-b", "DROPPED")],
        epics: vec![close("sp-e", "children terminal")],
        ..Snapshot::default()
    };
    let (c, acts) = task::decide(&h.cfg, &Carry::default(), &Input::Observed(snap), TICK).unwrap();
    assert_eq!(
        names(&acts),
        [task::SKEW_CHECK],
        "the batch waits on the skew check"
    );
    assert_eq!(
        c.pending.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        ["sp-a", "sp-b", "sp-e"]
    );
    let (_, acts) = task::decide(
        &h.cfg,
        &c,
        &Input::Outcome {
            effect: task::SKEW_CHECK.into(),
            ok: false,
            body: "exit 3".into(),
        },
        TICK,
    )
    .unwrap();
    assert!(
        acts.is_empty(),
        "a red skew check drops the batch: {acts:?}"
    );
}

/// A store that keeps listing `sp-a` as closable, with the skew check answering `skew`.
fn listed_with(skew: Result<&'static str, &'static str>) -> runtime::taskrig::TaskRig {
    let listing = json(&Snapshot {
        pass: Pass::Full,
        through_seq: Some(41),
        work: vec![close("sp-a", "LANDED")],
        ..Snapshot::default()
    });
    let mut rig = runtime::taskrig::TaskRig::new(1, t::handler::<H>(SET).registration())
        .unwrap()
        .double(task::OBSERVE, move |_| Ok(listing.clone()))
        .double(task::SKEW_CHECK, move |_| {
            skew.map(String::from).map_err(String::from)
        })
        .double(task::CLOSE, |input| {
            Ok(serde_json::from_str::<Close>(input).unwrap().id)
        });
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
    rig
}

fn closed() -> runtime::taskrig::TaskRig {
    listed_with(Ok("ok"))
}

fn skew_red() -> runtime::taskrig::TaskRig {
    listed_with(Err("exit 3"))
}

fn registration() -> runtime::event::Registration {
    t::handler::<H>(SET).registration()
}

fn tick() -> runtime::event::EventKind {
    runtime::event::EventKind::new(task::TICK, "")
}

#[test_id(tekp588)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&closed(), task::NAME);
    assert!(
        rows.iter().any(|k| k == "beads/sp-a") && rows.iter().any(|k| k == "through_seq"),
        "{rows:?}"
    );
    assert!(
        !rows.iter().any(|k| k == "full_at"),
        "a restart reads no full-pass clock, so its first tick runs a full pass: {rows:?}"
    );
    let rows = spira_runtime::tasks::a::kit::assert_kept_as_rows(&skew_red(), task::NAME);
    assert!(rows.iter().any(|k| k == "skew_red_at"), "{rows:?}");
}

#[test_id(tqvm4ct)]
#[test]
fn a_boot_closes_no_listed_bead_a_second_time() {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        closed,
        registration,
        task::STREAM,
        tick(),
    );
}

#[test_id(tmxftm1)]
#[test]
fn a_boot_does_not_ask_the_skew_check_again_inside_its_red_window() {
    spira_runtime::tasks::a::kit::assert_boot_matches_an_unstopped_run(
        skew_red,
        registration,
        task::STREAM,
        tick(),
    );
}

fn head_at(seq: u64) -> Input<Snapshot> {
    Input::Observed(Snapshot {
        through_seq: Some(seq),
        ..Snapshot::default()
    })
}

fn carried_at(seq: u64, full_at: u64) -> Carry {
    Carry {
        through_seq: Some(seq),
        full_at,
        ..Carry::default()
    }
}

#[test_id(tdunfox)]
#[test]
fn an_unchanged_head_inside_the_full_pass_window_asks_for_nothing() {
    let h = t::handler::<H>(SET);
    let (c, acts) = task::decide(&h.cfg, &carried_at(40, TICK), &head_at(40), 2 * TICK).unwrap();
    assert_eq!(
        (c, names(&acts)),
        (carried_at(40, TICK), Vec::<&str>::new())
    );
}

#[test_id(tcukjmt)]
#[test]
fn a_head_the_store_could_not_read_asks_for_no_scan_so_a_scan_answered_with_a_head_cannot_loop() {
    let h = t::handler::<H>(SET);
    let (c, acts) = task::decide(
        &h.cfg,
        &Carry::default(),
        &Input::Observed(Snapshot::default()),
        TICK,
    )
    .unwrap();
    assert_eq!((c, names(&acts)), (Carry::default(), Vec::<&str>::new()));
}

#[test_id(t0z5mxp)]
#[test]
fn a_moved_head_asks_for_an_incremental_scan_from_the_carried_seq() {
    let h = t::handler::<H>(SET);
    let (_, acts) = task::decide(&h.cfg, &carried_at(40, TICK), &head_at(52), 2 * TICK).unwrap();
    assert_eq!(names(&acts), [task::OBSERVE]);
    assert_eq!((acts[0].input.as_str(), acts[0].probe), ("since:40", true));
}

#[test_id(ta10jxo)]
#[test]
fn a_stale_full_pass_or_no_carried_seq_asks_for_a_full_scan() {
    let h = t::handler::<H>(SET);
    let (_, acts) = task::decide(
        &h.cfg,
        &carried_at(40, TICK),
        &head_at(40),
        TICK + 21_600_000,
    )
    .unwrap();
    assert_eq!(acts[0].input, "full");
    let (_, acts) = task::decide(&h.cfg, &Carry::default(), &head_at(40), TICK).unwrap();
    assert_eq!(acts[0].input, "full");
}

#[test_id(tc8cb9o)]
#[test]
fn a_scan_with_no_closes_still_moves_the_cursor_and_a_full_one_the_clock() {
    let h = t::handler::<H>(SET);
    let since = Input::Observed(Snapshot {
        pass: Pass::Since,
        through_seq: Some(52),
        ..Snapshot::default()
    });
    let (c, acts) = task::decide(&h.cfg, &carried_at(40, TICK), &since, 2 * TICK).unwrap();
    assert_eq!(
        (c, names(&acts)),
        (carried_at(52, TICK), Vec::<&str>::new())
    );
    let full = Input::Observed(Snapshot {
        pass: Pass::Full,
        through_seq: Some(52),
        ..Snapshot::default()
    });
    let (c, _) = task::decide(&h.cfg, &carried_at(40, TICK), &full, 3 * TICK).unwrap();
    assert_eq!((c.through_seq, c.full_at), (Some(52), 3 * TICK));
}

#[test_id(t5w4s0m)]
#[test]
fn a_changed_head_runs_an_incremental_scan_through_the_handler_and_closes_what_it_lists() {
    use std::sync::{Arc, Mutex};
    let inputs = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = inputs.clone();
    let head = json(&Snapshot {
        through_seq: Some(52),
        ..Snapshot::default()
    });
    let since = json(&Snapshot {
        pass: Pass::Since,
        through_seq: Some(52),
        work: vec![close("sp-a", "LANDED")],
        ..Snapshot::default()
    });
    let mut rig = runtime::taskrig::TaskRig::new(1, registration())
        .unwrap()
        .double(task::OBSERVE, move |input| {
            seen.lock().unwrap().push(input.to_string());
            match input {
                "" => Ok(head.clone()),
                "since:40" => Ok(since.clone()),
                other => Err(format!("unexpected input {other}")),
            }
        })
        .double(task::SKEW_CHECK, |_| Ok("ok".into()))
        .double(task::CLOSE, |input| {
            Ok(serde_json::from_str::<Close>(input).unwrap().id)
        });
    rig.tick(
        task::STREAM,
        runtime::event::EventKind::new(
            task::STATE,
            &serde_json::to_string(&carried_at(40, 0)).unwrap(),
        ),
    )
    .unwrap();
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
    assert_eq!(*inputs.lock().unwrap(), ["", "since:40"]);
    assert!(
        rig.requested()
            .iter()
            .any(|q| q.name == task::CLOSE && q.input.contains("sp-a")),
        "{:?}",
        rig.requested()
    );
}

#[test_id(t4aey2l)]
#[test]
fn a_scan_that_could_not_tell_holds_the_cursor() {
    let h = t::handler::<H>(SET);
    let snap = Snapshot {
        pass: Pass::Since,
        through_seq: Some(52),
        cannot_tell: Some("epics unreadable".into()),
        ..Snapshot::default()
    };
    let (later, _) = task::decide(
        &h.cfg,
        &Carry {
            through_seq: Some(40),
            ..Carry::default()
        },
        &Input::Observed(snap),
        TICK,
    )
    .unwrap();
    assert_eq!(later.through_seq, Some(40));
}

#[test_id(t9xj4uw)]
#[test]
fn a_full_pass_that_could_not_tell_stays_due() {
    let h = t::handler::<H>(SET);
    let snap = Snapshot {
        pass: Pass::Full,
        through_seq: Some(52),
        cannot_tell: Some("asks unreadable".into()),
        ..Snapshot::default()
    };
    let (later, _) = task::decide(
        &h.cfg,
        &Carry {
            through_seq: Some(40),
            full_at: 7,
            ..Carry::default()
        },
        &Input::Observed(snap),
        TICK,
    )
    .unwrap();
    assert_eq!(later.full_at, 7);
}

#[test_id(tse632y)]
#[test]
fn a_skew_red_or_failed_close_makes_the_next_scan_a_full_pass_so_the_bead_is_listed_again() {
    let h = t::handler::<H>(SET);
    let now = 30_000_000;
    let carry = Carry {
        through_seq: Some(52),
        full_at: now,
        ..Carry::default()
    };
    let red = Carry {
        pending: vec![close("sp-a", "LANDED")],
        ..carry.clone()
    };
    let (after_red, _) = task::decide(
        &h.cfg,
        &red,
        &Input::Outcome {
            effect: task::SKEW_CHECK.into(),
            ok: false,
            body: "red".into(),
        },
        now,
    )
    .unwrap();
    let later = now + 21_600_000;
    let head = Snapshot {
        pass: Pass::Head,
        through_seq: Some(52),
        ..Snapshot::default()
    };
    let (_, acts) =
        task::decide(&h.cfg, &after_red, &Input::Observed(head.clone()), later).unwrap();
    assert_eq!(acts[0].input, "full");

    let requested = Carry {
        beads: BTreeMap::from([("sp-a".to_string(), Phase::CloseRequested)]),
        ..carry
    };
    let (failed, _) = task::decide(
        &h.cfg,
        &requested,
        &Input::Outcome {
            effect: task::CLOSE.into(),
            ok: false,
            body: "sp-a: boom".into(),
        },
        now,
    )
    .unwrap();
    let (_, acts) = task::decide(&h.cfg, &failed, &Input::Observed(head), now + TICK).unwrap();
    assert_eq!(acts[0].input, "full");
}

#[test_id(tzeo2li)]
#[test]
fn a_close_lost_at_a_restart_leaves_the_bead_open_for_the_next_observe_to_close() {
    let listing = json(&Snapshot {
        pass: Pass::Full,
        through_seq: Some(41),
        work: vec![close("sp-a", "LANDED")],
        ..Snapshot::default()
    });
    let mut rig = runtime::taskrig::TaskRig::new(1, registration())
        .unwrap()
        .hanging(task::CLOSE)
        .double(task::OBSERVE, move |_| Ok(listing.clone()))
        .double(task::SKEW_CHECK, |_| Ok("ok".into()));
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
    rig.reopen(registration()).unwrap();
    rig.run_until_idle().unwrap();
    let carried = t::recorded::<H>(&rig).unwrap();
    assert_eq!(carried.beads.get("sp-a"), Some(&Phase::Open), "{carried:?}");
    assert!(
        !rig.wide_set("content.close.refused"),
        "a lost close is not refused"
    );
    rig.tick(task::STREAM, tick()).unwrap();
    assert_eq!(
        rig.requested()
            .iter()
            .filter(|q| q.name == task::CLOSE)
            .count(),
        2,
        "{:?}",
        rig.requested()
    );
}

#[test_id(t5yixtx)]
#[test]
fn a_skew_check_lost_at_a_restart_still_holds_the_closes_it_was_asked_for() {
    let listing = json(&Snapshot {
        pass: Pass::Full,
        through_seq: Some(41),
        work: vec![close("sp-a", "LANDED")],
        ..Snapshot::default()
    });
    let mut rig = runtime::taskrig::TaskRig::new(1, registration())
        .unwrap()
        .hanging(task::SKEW_CHECK)
        .double(task::OBSERVE, move |_| Ok(listing.clone()))
        .double(task::CLOSE, |input| {
            Ok(serde_json::from_str::<Close>(input).unwrap().id)
        });
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
    rig.reopen(registration()).unwrap();
    rig = rig.double(task::SKEW_CHECK, |_| Ok("ok".into()));
    rig.run_until_idle().unwrap();
    assert!(
        rig.requested()
            .iter()
            .any(|q| q.name == task::CLOSE && q.input.contains("sp-a")),
        "{:?}",
        rig.requested()
    );
}

fn lost(name: &str, input: &str) -> Input<Snapshot> {
    Input::Lost(spira_runtime::tasks::b::kit::Act {
        name: name.into(),
        key: format!("key/{name}"),
        input: input.into(),
        deadline_ms: 1_000,
        probe: false,
    })
}

fn asked_again(name: &str, input: &str) -> Vec<spira_runtime::tasks::b::kit::Act> {
    match lost(name, input) {
        Input::Lost(a) => vec![a],
        _ => unreachable!(),
    }
}

fn failed(effect: &str, body: &str) -> Input<Snapshot> {
    Input::Outcome {
        effect: effect.into(),
        ok: false,
        body: body.into(),
    }
}

#[test_id(tkgopif)]
#[test]
fn decide_reopens_a_lost_close_asks_a_lost_skew_check_again_and_reads_a_failure_as_before() {
    let h = t::handler::<H>(SET);
    let carry = |phase, full_at| Carry {
        beads: BTreeMap::from([("sp-a".to_string(), phase)]),
        full_at,
        ..Carry::default()
    };
    let input = serde_json::to_string(&close("sp-a", "LANDED")).unwrap();
    assert_eq!(
        task::decide(
            &h.cfg,
            &carry(Phase::CloseRequested, 7),
            &lost(task::CLOSE, &input),
            TICK
        )
        .unwrap(),
        (carry(Phase::Open, 0), vec![])
    );
    assert!(task::TRANSITIONS.contains(&(Phase::CloseRequested, "close:lost", Phase::Open)));
    assert_eq!(
        task::decide(
            &h.cfg,
            &carry(Phase::CloseRequested, 7),
            &failed(task::CLOSE, "sp-a: why"),
            TICK
        )
        .unwrap(),
        (carry(Phase::Failed, 0), vec![])
    );
    let pending = Carry {
        pending: vec![close("sp-a", "LANDED")],
        ..Carry::default()
    };
    assert_eq!(
        task::decide(&h.cfg, &pending, &lost(task::SKEW_CHECK, ""), TICK).unwrap(),
        (pending.clone(), asked_again(task::SKEW_CHECK, ""))
    );
    assert_eq!(
        task::decide(
            &h.cfg,
            &pending,
            &failed(task::SKEW_CHECK, "sp-a: why"),
            TICK
        )
        .unwrap(),
        (
            Carry {
                skew_red_at: Some(TICK),
                ..Carry::default()
            },
            vec![]
        )
    );
}

#[test_id(tev41r1)]
#[test]
fn a_listed_withdrawal_is_a_close_under_its_ask_id_so_the_close_effect_applies_it() {
    let out = "would withdraw ask sp-a (work item sp-w LANDED)\nwould close sp-b (lifecycle DONE)\nreconcile-content: 2 would close (dry run; --apply to write)";
    let listed: Vec<(String, String)> = task::parse_dry_run(out)
        .into_iter()
        .map(|c| (c.id, c.why))
        .collect();
    assert_eq!(
        listed,
        [
            ("sp-a".to_string(), "work item sp-w LANDED".to_string()),
            ("sp-b".to_string(), "lifecycle DONE".to_string())
        ]
    );
}

#[test_id(tj4m1c1)]
#[test]
fn two_idle_full_passes_commit_no_full_at() {
    let set: &[(&str, &str)] = &[(task::CADENCE_KEY, "600"), (task::FULL_PASS_KEY, "600")];
    let scans = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = scans.clone();
    let mut rig = runtime::taskrig::TaskRig::new(1, t::handler::<H>(set).registration())
        .unwrap()
        .double(task::OBSERVE, move |input| {
            let pass = if input == "full" {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Pass::Full
            } else {
                Pass::Head
            };
            Ok(json(&Snapshot {
                pass,
                through_seq: Some(40),
                ..Snapshot::default()
            }))
        });
    let (_, stream, kind) = H::boot();
    rig.tick(stream, kind).unwrap();
    rig.advance(2 * TICK).unwrap();
    let (warm, warm_scans) = (
        rig.journal.commits().len(),
        scans.load(std::sync::atomic::Ordering::SeqCst),
    );
    rig.advance(2 * TICK).unwrap();
    assert!(
        scans.load(std::sync::atomic::Ordering::SeqCst) >= warm_scans + 2,
        "two full passes ran"
    );
    assert_eq!(rig.journal.commits().split_off(warm), vec![]);
}
