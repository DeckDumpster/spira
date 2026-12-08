//! Acceptance T1–T6 for `batcher.forge`, instantiated from its contract
//! (`wiki/projects/spira/designs/tasks/batcher-forge.md`, Acceptance) on `TaskRig`. T6 runs two
//! virtual days (the contract asks seven, with a sim `queue.step`).

use std::collections::BTreeMap;

use runtime::event::EventKind;

spira_runtime::family_a_acceptance! {
    module: batcher_forge,
    registration: BatcherForge::new(BTreeMap::new()).registration(),
    tick: EventKind::new(TICK, ""),
    test_ids: [ #[test_id(ts7ftfn)] #[test_id(tji6apb)] #[test_id(t4tirwv)] #[test_id(tkuivja)] #[test_id(tyha3rb)] ],
}

const NOW: u64 = 1_793_000_000_000;

fn certified(id: &str, tip: &str) -> Member {
    Member {
        id: id.into(),
        state: "CERTIFIED".into(),
        version: 7,
        tip: tip.into(),
        sifted_tip: Some(tip.into()),
        title: format!("{id} work"),
        priority: 2,
        ..Member::default()
    }
}

fn repo(pool: Vec<Member>) -> Repo {
    let branch_tips = pool.iter().map(|m| (m.id.clone(), m.tip.clone())).collect();
    Repo {
        pool,
        branch_tips,
        base_sha: "b1".into(),
        base_confirmed: true,
        ..Repo::default()
    }
}

/// The contract's idle fixture: one queue repo, an empty pool, no open batch.
fn idle() -> Snapshot {
    Snapshot {
        enabled: true,
        repos: [("deckdumpster".to_string(), repo(vec![]))].into(),
        now_ms: NOW,
    }
}

/// Two certified beads waiting and no open batch: a cut.
fn busy() -> Snapshot {
    Snapshot {
        repos: [(
            "deckdumpster".to_string(),
            repo(vec![certified("dd-a", "t1"), certified("dd-b", "t2")]),
        )]
        .into(),
        ..idle()
    }
}

#[test_id(t65wlk6)]
#[test]
fn t3_every_row_of_the_state_table_is_taken() {
    for (from, on, to) in TABLE {
        assert_eq!(step(*from, *on), Ok(*to), "{from:?} × {on:?}");
    }
}

#[test_id(t474m94)]
#[test]
fn t3_batch_open_in_open_is_refused_naming_open() {
    let refused =
        step(State::Open, Trigger::BatchOpen).expect_err("a second batch_open is illegal");
    assert!(refused.contains("Open"), "{refused}");
}

#[test_id(t2ag42t)]
#[test]
fn t3_the_recorded_carry_is_the_carry_read() {
    let mut r = rig(1, busy());
    // The first held tick notes its round, changing the carry after that probe was asked.
    again(&mut r, 2);
    kit::assert_unpoisoned(&r, STREAM);
    kit::assert_read_equals_record::<Carry>(&r, STATE, OBSERVE);
}

/// T2's second shape: disabled, with a waiting set already paged, is silent.
#[test_id(t2iahyc)]
#[test]
fn t2_disabled_with_an_unchanged_waiting_set_is_silent() {
    let mut r = rig(
        1,
        Snapshot {
            enabled: false,
            ..busy()
        },
    );
    kit::assert_unpoisoned(&r, STREAM);
    assert_silent_tick(&mut r, STREAM);
    kit::assert_unpoisoned(&r, STREAM);
}

/// A disabled repo with work waiting is `Disabled`, and a tick over the same waiting set does nothing.
#[test_id(tp89hj8)]
#[test]
fn t5_a_disabled_repo_with_work_waiting_is_disabled_and_stays_quiet() {
    let (carry, _) = decide(
        &Carry::default(),
        &Snapshot {
            enabled: false,
            ..busy()
        },
    );
    assert_eq!(carry.repos["deckdumpster"].state, State::Disabled);
    assert!(
        decide(
            &carry,
            &Snapshot {
                enabled: false,
                ..busy()
            }
        )
        .1
        .is_empty(),
        "the same waiting set asks nothing twice"
    );
}

/// `main.rs:285-288`: an open batch means no cut; its settlement is handed to queue.step.
#[test_id(t4acu7r)]
#[test]
fn t5_an_open_batch_is_handed_to_queue_step_not_cut() {
    let mut s = busy();
    s.repos.get_mut("deckdumpster").unwrap().open_batch = Some(Batch {
        pr: 12,
        head: "h1".into(),
        members: vec!["dd-a".into()],
    });
    let (_, acts) = decide(&Carry::default(), &s);
    assert!(acts.iter().any(|a| a.effect == SETTLE_WANTED), "{acts:?}");
    assert!(
        acts.iter()
            .all(|a| a.effect != ASSEMBLE && a.effect != BATCH_OPEN),
        "{acts:?}"
    );
}

/// The cut: certified members are fetched then assembled.
#[test_id(t9nr9sy)]
#[test]
fn t5_a_certified_pool_is_fetched_then_assembled() {
    let (carry, acts) = decide(&Carry::default(), &busy());
    let order: Vec<&str> = acts.iter().map(|a| a.effect.as_str()).collect();
    assert_eq!(order, [FETCH, ASSEMBLE], "{acts:?}");
    assert_eq!(carry.repos["deckdumpster"].state, State::Assembling);
}

/// A member refused for an unlanded prerequisite is carried with it, whether or not the pass cuts.
#[test_id(tpcg6xx)]
#[test]
fn a_member_refused_for_an_unlanded_dep_is_carried_with_that_dep() {
    let blocked = Member {
        deps: vec!["dd-base".into()],
        ..certified("dd-a", "t1")
    };
    let landed = Member {
        deps: vec!["dd-done".into()],
        ..certified("dd-b", "t2")
    };
    let s = Snapshot {
        repos: [(
            "deckdumpster".to_string(),
            Repo {
                blockers: vec!["dd-base".into()],
                ..repo(vec![blocked, landed])
            },
        )]
        .into(),
        ..idle()
    };
    let (carry, _) = decide(&Carry::default(), &s);
    let json = serde_json::to_value(&carry).unwrap();
    assert_eq!(json["repos"]["deckdumpster"]["blocked"]["dd-a"], "dd-base");
    assert!(
        json["repos"]["deckdumpster"]["blocked"]
            .get("dd-b")
            .is_none(),
        "{json}"
    );
}

fn at_work() -> TaskRig {
    let mut r = rig(1, busy());
    r.advance(CADENCE_MS).unwrap();
    r
}

#[test_id(twqkpmk)]
#[test]
fn the_carry_is_kept_as_rows_and_not_as_one_whole_row() {
    kit::assert_kept_as_rows(&at_work(), NAME);
}

#[test_id(teq1iip)]
#[test]
fn a_boot_repeats_no_side_effect_and_misses_none() {
    kit::assert_boot_matches_an_unstopped_run(
        at_work,
        registration,
        STREAM,
        EventKind::new(TICK, ""),
    );
}

fn read(id: &str, provisional: bool) -> batcher::core::Member {
    batcher::core::Member {
        id: id.into(),
        tip: "t1".into(),
        title: format!("{id} work"),
        priority: Some(2),
        express: false,
        base_fix: false,
        certified_at: 5,
        stack: BTreeMap::new(),
        blocked_by: vec![],
        provisional,
        entangled: vec![],
    }
}

/// A snapshot of one repo as the probe builds it from the pool read.
fn observed(
    certified: Vec<batcher::core::Member>,
    left_out: Vec<batcher_cut::io::LeftOut>,
) -> Snapshot {
    Snapshot {
        repos: [(
            "deckdumpster".to_string(),
            observed_repo(certified, left_out, None, "b1".into()),
        )]
        .into(),
        ..idle()
    }
}

#[test_id(toqrq04)]
#[test]
fn the_probe_keeps_a_provisional_member_submitted_and_a_certified_one_certified() {
    let states: Vec<(String, String)> = observed_repo(
        vec![read("dd-a", true), read("dd-b", false)],
        vec![],
        None,
        "b1".into(),
    )
    .pool
    .into_iter()
    .map(|m| (m.id, m.state))
    .collect();
    assert_eq!(
        states,
        [
            ("dd-a".to_string(), "SUBMITTED".to_string()),
            ("dd-b".to_string(), "CERTIFIED".to_string())
        ]
    );
}

#[test_id(tr2iwn8)]
#[test]
fn a_lone_marked_submitted_member_is_cut() {
    let (_, acts) = decide(
        &Carry::default(),
        &observed(vec![read("dd-a", true)], vec![]),
    );
    assert_eq!(
        acts.iter().map(|a| a.effect.as_str()).collect::<Vec<_>>(),
        [FETCH, ASSEMBLE],
        "{acts:?}"
    );
    let leg: spira_runtime::tasks::a::batcher_local::Leg =
        serde_json::from_str(&acts[1].input).unwrap();
    assert_eq!(leg.members, [("dd-a".to_string(), "t1".to_string())]);
}

fn uncertified(id: &str) -> batcher_cut::io::LeftOut {
    batcher_cut::io::LeftOut {
        id: id.into(),
        tip: "t1".into(),
        cause: batcher_cut::io::Cause::Uncertified,
    }
}

fn named(acts: &[Act]) -> Vec<Vec<batcher_cut::io::LeftOut>> {
    acts.iter()
        .filter(|a| a.effect == NOTE_LEFT_OUT)
        .map(|a| {
            serde_json::from_str(
                &serde_json::from_str::<spira_runtime::tasks::a::batcher_local::Leg>(&a.input)
                    .unwrap()
                    .why,
            )
            .unwrap()
        })
        .collect()
}

#[test_id(thcg3kg)]
#[test]
fn a_row_the_cut_leaves_out_is_noted_once_per_change_of_the_set() {
    let snap = observed(vec![], vec![uncertified("dd-a")]);
    let (carry, acts) = decide(&Carry::default(), &snap);
    assert_eq!(named(&acts), [vec![uncertified("dd-a")]], "{acts:?}");
    let (_, again) = decide(&carry, &snap);
    assert!(
        again.is_empty(),
        "the same set is not noted twice: {again:?}"
    );
}

#[test_id(tec6msh)]
#[test]
fn a_member_the_selection_sets_aside_is_noted_with_its_cause() {
    let blocked = batcher::core::Member {
        blocked_by: vec!["dd-base".into()],
        ..read("dd-a", true)
    };
    let mut snap = observed(vec![blocked], vec![]);
    snap.repos.get_mut("deckdumpster").unwrap().blockers = vec!["dd-base".into()];
    let (_, acts) = decide(&Carry::default(), &snap);
    let causes: Vec<_> = named(&acts)
        .concat()
        .into_iter()
        .map(|l| (l.id, l.cause))
        .collect();
    assert_eq!(
        causes,
        [(
            "dd-a".to_string(),
            batcher_cut::io::Cause::Blocked {
                dep: "dd-base".into()
            }
        )],
        "{acts:?}"
    );
}

#[test_id(tuqc8le)]
#[test]
fn a_failed_note_is_asked_again_on_the_next_tick() {
    let snap = observed(vec![], vec![uncertified("dd-a")]);
    let (carry, acts) = decide(&Carry::default(), &snap);
    let leg = serde_json::from_str(&acts[0].input).unwrap();
    let (carry, _) = on_outcome(&carry, NOTE_LEFT_OUT, false, "store down", &leg, NOW);
    assert_eq!(named(&decide(&carry, &snap).1).len(), 1);
}

#[test_id(t82hhoi)]
#[test]
fn an_open_batch_notes_nothing() {
    let mut snap = observed(vec![], vec![uncertified("dd-a")]);
    snap.repos.get_mut("deckdumpster").unwrap().open_batch = Some(Batch {
        pr: 12,
        head: "h1".into(),
        members: vec![],
    });
    let (_, acts) = decide(&Carry::default(), &snap);
    assert!(named(&acts).is_empty(), "{acts:?}");
}

#[test_id(tz0gzx7)]
#[test]
fn a_member_whose_round_is_held_is_noted_with_that_cause() {
    let snap = observed(vec![read("dd-a", true)], vec![]);
    let (carry, acts) = decide(&Carry::default(), &snap);
    let leg = serde_json::from_str(&acts[1].input).unwrap();
    let (carry, _) = on_outcome(&carry, ASSEMBLE, true, r#"{"merged":[]}"#, &leg, NOW);
    let (carry, acts) = decide(&carry, &snap);
    assert!(
        acts.iter().all(|a| a.effect != ASSEMBLE),
        "a held round is not cut again: {acts:?}"
    );
    let noted: Vec<_> = named(&acts)
        .concat()
        .into_iter()
        .map(|l| (l.id.clone(), l.tag()))
        .collect();
    assert_eq!(
        noted,
        [("dd-a".to_string(), "round-held".to_string())],
        "{acts:?}"
    );
    assert!(
        named(&decide(&carry, &snap).1).is_empty(),
        "once per change"
    );
}

/// A carry waiting in `state` on a round whose effect the scheduler may or may not hold.
fn waiting_on_a_round(state: State) -> Carry {
    let rc = RepoCarry {
        state,
        round_key: Some("sp-gyucje:a69188d0".into()),
        ..RepoCarry::default()
    };
    Carry {
        repos: [("deckdumpster".to_string(), rc)].into(),
    }
}

fn one_submitted_flying(in_flight: Option<Vec<String>>) -> Snapshot {
    let mut s = observed(vec![read("sp-0iavy8.1", true)], vec![]);
    s.repos.get_mut("deckdumpster").unwrap().in_flight = in_flight;
    s
}

#[test_id(tdyir61)]
#[test]
fn an_assembling_or_opening_carry_with_its_effect_not_in_flight_is_cut_again() {
    for state in [State::Assembling, State::Opening] {
        let (carry, acts) = decide(
            &waiting_on_a_round(state),
            &one_submitted_flying(Some(vec![])),
        );
        assert_eq!(
            acts.iter().map(|a| a.effect.as_str()).collect::<Vec<_>>(),
            [FETCH, ASSEMBLE],
            "{state:?}: {acts:?}"
        );
        assert_eq!(
            carry.repos["deckdumpster"].state,
            State::Assembling,
            "{state:?}"
        );
        assert_ne!(
            carry.repos["deckdumpster"].round_key.as_deref(),
            Some("sp-gyucje:a69188d0"),
            "{state:?}"
        );
    }
}

#[test_id(tpsmo3q)]
#[test]
fn an_assemble_or_batch_open_in_flight_is_left_alone() {
    for (state, effect) in [(State::Assembling, ASSEMBLE), (State::Opening, BATCH_OPEN)] {
        for in_flight in [Some(vec![effect.to_string()]), None] {
            let before = waiting_on_a_round(state);
            let (carry, acts) = decide(&before, &one_submitted_flying(in_flight.clone()));
            assert!(acts.is_empty(), "{state:?} {in_flight:?}: {acts:?}");
            assert_eq!(carry.repos["deckdumpster"].state, state, "{in_flight:?}");
            assert_eq!(
                carry.repos["deckdumpster"].round_key, before.repos["deckdumpster"].round_key,
                "{state:?} {in_flight:?}"
            );
        }
    }
}

#[test_id(ti2rq8d)]
#[test]
fn a_carried_assembling_round_with_nothing_in_flight_is_cut_through_the_handler() {
    use spira_runtime::tasks::a::batcher_local::{Assembled, Leg};
    let snapshot = serde_json::to_string(&one_submitted_flying(None)).unwrap();
    let assembled = serde_json::to_string(&Assembled {
        merged: vec![("sp-0iavy8.1".into(), "t1".into())],
        ..Assembled::default()
    })
    .unwrap();
    let mut r = TaskRig::new(1, BatcherForge::new(BTreeMap::new()).registration())
        .unwrap()
        .double(OBSERVE, move |_| Ok(snapshot.clone()))
        .double(ASSEMBLE, move |_| Ok(assembled.clone()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, ASSEMBLE].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(
        STREAM,
        EventKind::new(
            STATE,
            &serde_json::to_string(&waiting_on_a_round(State::Assembling)).unwrap(),
        ),
    )
    .unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS * 2).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    let names: Vec<&str> = r.requested().iter().map(|q| q.name.as_str()).collect();
    let cut = names
        .iter()
        .position(|n| *n == ASSEMBLE)
        .unwrap_or_else(|| panic!("no assemble was requested: {names:?}"));
    let open = r.requested()[cut..]
        .iter()
        .find(|q| q.name == BATCH_OPEN)
        .unwrap_or_else(|| panic!("no batch_open followed: {names:?}"));
    let leg: Leg = serde_json::from_str(&open.input).unwrap();
    assert_eq!(leg.members, [("sp-0iavy8.1".to_string(), "t1".to_string())]);
}

/// The PR opens without its screenshots; they are asked for once, after it exists.
#[test_id(t4swm4o)]
#[test]
fn an_opened_batch_pr_asks_for_its_shots_once() {
    use spira_runtime::tasks::a::batcher_local::{Assembled, Leg};
    let mut world = one_submitted_flying(None);
    let before = serde_json::to_string(&world).unwrap();
    world.repos.get_mut("deckdumpster").unwrap().open_batch = Some(Batch {
        pr: 378,
        head: "h-round".into(),
        members: vec!["sp-0iavy8.1".into()],
    });
    let after = serde_json::to_string(&world).unwrap();
    let opened = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw = opened.clone();
    let assembled = serde_json::to_string(&Assembled {
        merged: vec![("sp-0iavy8.1".into(), "t1".into())],
        base: "b1".into(),
        ..Assembled::default()
    })
    .unwrap();
    let mut r = TaskRig::new(1, BatcherForge::new(BTreeMap::new()).registration())
        .unwrap()
        .double(OBSERVE, move |_| {
            Ok(if saw.load(std::sync::atomic::Ordering::SeqCst) {
                after.clone()
            } else {
                before.clone()
            })
        })
        .double(ASSEMBLE, move |_| Ok(assembled.clone()))
        .double(BATCH_OPEN, move |_| {
            opened.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(r#"{"pr":"378","head":"h-round"}"#.into())
        });
    for e in EFFECTS
        .iter()
        .filter(|e| ![OBSERVE, ASSEMBLE, BATCH_OPEN].contains(e))
    {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(
        STREAM,
        EventKind::new(
            STATE,
            &serde_json::to_string(&waiting_on_a_round(State::Assembling)).unwrap(),
        ),
    )
    .unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS * 2).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    let names: Vec<&str> = r.requested().iter().map(|q| q.name.as_str()).collect();
    let open = names
        .iter()
        .position(|n| *n == BATCH_OPEN)
        .unwrap_or_else(|| panic!("no batch_open was requested: {names:?}"));
    let shots: Vec<usize> = (0..names.len()).filter(|i| names[*i] == SHOTS).collect();
    assert!(
        matches!(shots[..], [at] if at > open),
        "one shots request follows the open: {names:?}"
    );
    let input = &r.requested()[shots[0]].input;
    let leg: Leg = serde_json::from_str(input).unwrap();
    assert_eq!(
        (
            leg.repo.as_str(),
            leg.base.as_str(),
            leg.head.as_str(),
            leg.key.as_str()
        ),
        ("deckdumpster", "b1", "h-round", "deckdumpster:b1:h-round")
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(input).unwrap()["pr"],
        "378",
        "{input}"
    );
}

/// A forge repo whose round tree holds member `sp-aaa`, with doubles for `queue`, `testenv`
/// and the forge, each recording that it ran.
fn forge_fixture(
    d: &std::path::Path,
) -> (
    batcher_cut::io::Env,
    batcher_cut::io::Repo,
    spira_runtime::tasks::a::batcher_local::Leg,
) {
    let tree = d.join("tree");
    std::fs::create_dir_all(&tree).unwrap();
    testkit::git(&tree, &["init", "-q", "-b", "main"]);
    testkit::git(&tree, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let base = testkit::git(&tree, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    testkit::git(&tree, &["checkout", "-q", "-b", "spira/sp-aaa"]);
    std::fs::write(tree.join("work"), "work").unwrap();
    testkit::git(&tree, &["add", "work"]);
    testkit::git(&tree, &["commit", "-q", "-m", "sp-aaa: work"]);
    let head = testkit::git(&tree, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let at = d.display();
    testkit::write_exe(
        d.join("queue"),
        &format!("#!/bin/sh\ncat > {at}/body\necho pr=378\n"),
    );
    testkit::write_exe(d.join("testenv"), &format!("#!/bin/sh\ntouch {at}/captured\n[ ! -e {at}/capture-fails ] || {{ echo 'no page' >&2; exit 1; }}\n"));
    std::fs::write(
        d.join("forge.sh"),
        format!(
            "printf '%s|' \"$1\" \"$3\" \"$4\" > {at}/commented\n[ ! -e {at}/comment-refused ]\n"
        ),
    )
    .unwrap();
    let repo = batcher_cut::io::Repo {
        name: "alpha".into(),
        path: tree.clone(),
        base: "main".into(),
        forge: d.join("forge.sh"),
        land: batcher_cut::io::Land::Local,
    };
    let leg = spira_runtime::tasks::a::batcher_local::Leg {
        members: vec![("sp-aaa".into(), head.clone())],
        wt: tree.display().to_string(),
        base,
        head,
        pr: "378".into(),
        ..spira_runtime::tasks::a::batcher_local::Leg::on("alpha")
    };
    (batcher_cut::io::lifecycle_tests_env(d), repo, leg)
}

#[test_id(t9ipbwr)]
#[test]
fn batch_open_answers_the_head_it_opened_and_captures_nothing() {
    let d = testkit::TempDir::new("forge-edge-open");
    let (env, repo, leg) = forge_fixture(d.path());
    let opened = edge::open_pr(&env, &repo, &leg).unwrap();
    assert_eq!(
        (opened.pr.as_str(), opened.head.as_str()),
        ("378", leg.head.as_str())
    );
    assert!(
        d.path().join("body").exists(),
        "control: the batch was opened through queue"
    );
    assert!(
        !d.path().join("captured").exists(),
        "batch_open ran testenv"
    );
}

#[test_id(tlt3fdo)]
#[test]
fn shots_comments_the_section_on_the_pr_and_reports_a_refused_comment() {
    let d = testkit::TempDir::new("forge-edge-shots");
    let (env, repo, leg) = forge_fixture(d.path());
    let commented = d.path().join("commented");
    assert_eq!(edge::post_shots(&env, &repo, &leg, None).unwrap(), "");
    assert!(
        d.path().join("captured").exists() && !commented.exists(),
        "no pages, so nothing to post"
    );
    std::fs::write(d.path().join("capture-fails"), "").unwrap();
    let section = edge::post_shots(&env, &repo, &leg, None).unwrap();
    assert!(section.contains("capture failed: "), "{section}");
    assert_eq!(
        std::fs::read_to_string(&commented).unwrap(),
        format!("pr-comment|378|{section}|")
    );
    std::fs::write(d.path().join("comment-refused"), "").unwrap();
    let refused = edge::post_shots(&env, &repo, &leg, None).unwrap_err();
    assert!(refused.contains("pr-comment 378"), "{refused}");
}

/// The rig after three cadences with `hung` requested and never answered.
fn waiting_out_a_hung(hung: &str) -> TaskRig {
    let assembled = serde_json::to_string(&spira_runtime::tasks::a::batcher_local::Assembled {
        merged: vec![("dd-a".into(), "t1".into())],
        ..Default::default()
    })
    .unwrap();
    let mut r = TaskRig::new(1, BatcherForge::new(BTreeMap::new()).registration())
        .unwrap()
        .hanging(hung)
        .double(OBSERVE, |_| Ok(serde_json::to_string(&busy()).unwrap()))
        .double(ASSEMBLE, move |_| Ok(assembled.clone()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, ASSEMBLE].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS * 3).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    r
}

/// How often the cut's answered fetch, its assemble and its open were asked. The engine refuses
/// a second ask of a hung effect, so only the fetch shows a re-cut under it.
fn cut_asks(r: &TaskRig) -> [usize; 3] {
    [FETCH, ASSEMBLE, BATCH_OPEN]
        .map(|name| r.requested().iter().filter(|q| q.name == name).count())
}

#[test_id(t77erau)]
#[test]
fn a_hanging_assemble_is_asked_once() {
    assert_eq!(cut_asks(&waiting_out_a_hung(ASSEMBLE)), [1, 1, 0]);
}

#[test_id(tl8l85j)]
#[test]
fn a_hanging_batch_open_is_asked_once() {
    assert_eq!(cut_asks(&waiting_out_a_hung(BATCH_OPEN)), [1, 1, 1]);
}

#[test_id(t842jp4)]
#[test]
fn a_forge_assemble_held_by_a_halt_is_waited_for_and_released_once() {
    let assembled = serde_json::to_string(&spira_runtime::tasks::a::batcher_local::Assembled {
        merged: vec![("dd-a".into(), "t1".into())],
        ..Default::default()
    })
    .unwrap();
    let mut r = TaskRig::new(1, BatcherForge::new(BTreeMap::new()).registration())
        .unwrap()
        .double(OBSERVE, |_| Ok(serde_json::to_string(&busy()).unwrap()))
        .double(ASSEMBLE, move |_| Ok(assembled.clone()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, ASSEMBLE].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r.deliver(
        runtime::event::HALT_STREAM,
        EventKind::new(runtime::event::SCHEDULER_HALTED, "test"),
    )
    .unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS * 3).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    let held = r
        .journaled()
        .iter()
        .filter(|e| e.kind.tag == runtime::event::EFFECT_HELD)
        .filter(|e| {
            serde_json::from_str::<serde_json::Value>(&e.kind.body).unwrap()["spec"]["name"]
                == ASSEMBLE
        })
        .count();
    let carry: Carry = r
        .journaled()
        .iter()
        .rev()
        .find(|e| e.kind.tag == STATE)
        .map(|e| serde_json::from_str(&e.kind.body).unwrap())
        .expect("a recorded carry");
    assert_eq!(
        (held, carry.repos["deckdumpster"].state),
        (1, State::Assembling)
    );
    r.deliver(
        runtime::event::HALT_STREAM,
        EventKind::new(runtime::event::SCHEDULER_RESUMED, ""),
    )
    .unwrap();
    assert_eq!(cut_asks(&r), [1, 1, 1]);
}

#[test_id(t5n898r)]
#[test]
fn a_forgotten_round_is_not_cut_again_while_the_forge_is_disabled() {
    let (carry, acts) = decide(
        &waiting_on_a_round(State::Assembling),
        &Snapshot {
            enabled: false,
            ..one_submitted_flying(Some(vec![]))
        },
    );
    assert!(
        acts.iter()
            .all(|a| a.effect != FETCH && a.effect != ASSEMBLE),
        "{acts:?}"
    );
    assert_eq!(carry.repos["deckdumpster"].state, State::Disabled);
}

/// The forge task with every effect but `assemble` answering `{}`.
fn restarted_world(r: TaskRig, assembled: String) -> TaskRig {
    let mut r = r
        .double(OBSERVE, |_| Ok(serde_json::to_string(&busy()).unwrap()))
        .double(ASSEMBLE, move |_| Ok(assembled.clone()));
    for e in EFFECTS.iter().filter(|e| ![OBSERVE, ASSEMBLE].contains(e)) {
        r = r.double(e, |_| Ok("{}".into()));
    }
    r
}

#[test_id(t4ulool)]
#[test]
fn an_assemble_lost_at_a_restart_is_asked_again_for_the_members_the_cut_chose() {
    use spira_runtime::tasks::a::batcher_local::{Assembled, Leg};
    let assembled = serde_json::to_string(&Assembled {
        merged: vec![("dd-a".into(), "t1".into())],
        ..Assembled::default()
    })
    .unwrap();
    let fresh = TaskRig::new(1, BatcherForge::new(BTreeMap::new()).registration())
        .unwrap()
        .hanging(ASSEMBLE);
    let mut r = restarted_world(fresh, assembled);
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        cut_asks(&r),
        [1, 1, 0],
        "the assemble is in flight at the restart"
    );
    r.reopen(BatcherForge::new(BTreeMap::new()).registration())
        .unwrap();
    // The open the retried assemble leads to stays in flight: an answer would start another round.
    let mut r = r.hanging(BATCH_OPEN);
    r.run_until_idle().unwrap();
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS * 2).unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    assert_eq!(
        cut_asks(&r)[0],
        1,
        "one fetch: no re-cut: {:?}",
        cut_asks(&r)
    );
    let open = r
        .requested()
        .iter()
        .find(|q| q.name == BATCH_OPEN)
        .expect("a batch_open follows the retried assemble");
    let leg: Leg = serde_json::from_str(&open.input).unwrap();
    assert_eq!(leg.members, [("dd-a".to_string(), "t1".to_string())]);
}

#[test_id(tlkbdrx)]
#[test]
fn a_batch_open_lost_at_a_restart_is_asked_again_with_the_same_leg() {
    use spira_runtime::tasks::a::batcher_local::{Assembled, Leg};
    let assembled = serde_json::to_string(&Assembled {
        merged: vec![("dd-a".into(), "t1".into())],
        ..Assembled::default()
    })
    .unwrap();
    let fresh = TaskRig::new(1, BatcherForge::new(BTreeMap::new()).registration())
        .unwrap()
        .hanging(BATCH_OPEN);
    let mut r = restarted_world(fresh, assembled);
    r.tick(STREAM, EventKind::new(TICK, "")).unwrap();
    r.advance(CADENCE_MS).unwrap();
    assert_eq!(
        cut_asks(&r),
        [1, 1, 1],
        "the batch_open is in flight at the restart"
    );
    r.reopen(BatcherForge::new(BTreeMap::new()).registration())
        .unwrap();
    r.run_until_idle().unwrap();
    kit::assert_unpoisoned(&r, STREAM);
    assert_eq!(cut_asks(&r), [1, 1, 2]);
    let legs: Vec<Leg> = r
        .requested()
        .iter()
        .filter(|q| q.name == BATCH_OPEN)
        .map(|q| serde_json::from_str(&q.input).unwrap())
        .collect();
    assert_eq!(legs[0], legs[1]);
}

#[test_id(thugvpq)]
#[test]
fn an_opening_round_whose_pr_is_already_open_is_adopted_not_opened_again() {
    for in_flight in [Some(vec![]), Some(vec![BATCH_OPEN.to_string()]), None] {
        let rc = RepoCarry {
            state: State::Opening,
            round_key: Some("dd-a:t1".into()),
            members: vec![("dd-a".into(), "t1".into())],
            ..RepoCarry::default()
        };
        let carry = Carry {
            repos: [("deckdumpster".to_string(), rc)].into(),
        };
        let mut s = busy();
        let repo = s.repos.get_mut("deckdumpster").unwrap();
        repo.open_batch = Some(Batch {
            pr: 12,
            head: String::new(),
            members: vec!["dd-a".into()],
        });
        repo.in_flight = in_flight.clone();
        let (next, acts) = decide(&carry, &s);
        assert_eq!(
            next.repos["deckdumpster"].state,
            State::Open,
            "{in_flight:?}"
        );
        assert!(
            acts.iter()
                .all(|a| a.effect != BATCH_OPEN && a.effect != FETCH),
            "{in_flight:?}: {acts:?}"
        );
    }
}

#[test_id(tqd6pvp)]
#[test]
fn an_open_batch_with_other_members_is_not_adopted() {
    let rc = RepoCarry {
        state: State::Opening,
        round_key: Some("dd-a:t1".into()),
        members: vec![("dd-a".into(), "t1".into())],
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("deckdumpster".to_string(), rc)].into(),
    };
    let mut s = busy();
    s.repos.get_mut("deckdumpster").unwrap().open_batch = Some(Batch {
        pr: 12,
        head: String::new(),
        members: vec!["dd-z".into()],
    });
    let (next, _) = decide(&carry, &s);
    assert_eq!(next.repos["deckdumpster"].state, State::Opening);
}

#[test_id(t8frzr3)]
#[test]
fn an_opening_round_whose_batch_record_has_no_pr_is_not_adopted() {
    let rc = RepoCarry {
        state: State::Opening,
        round_key: Some("dd-a:t1".into()),
        members: vec![("dd-a".into(), "t1".into())],
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("deckdumpster".to_string(), rc)].into(),
    };
    let mut s = busy();
    let repo = s.repos.get_mut("deckdumpster").unwrap();
    repo.open_batch = Some(Batch {
        pr: 0,
        head: String::new(),
        members: vec!["dd-a".into()],
    });
    repo.in_flight = Some(vec![BATCH_OPEN.to_string()]);
    let (next, _) = decide(&carry, &s);
    assert_eq!(next.repos["deckdumpster"].state, State::Opening);
}

#[test_id(t20vgzv)]
#[test]
fn the_batch_open_runner_answers_the_pr_already_open_for_its_members() {
    use batcher_cut::io::OpenBatch;
    let ids = |v: &[&str]| {
        v.iter()
            .map(|id| (id.to_string(), "t1".to_string()))
            .collect::<Vec<_>>()
    };
    let open = |pr: &str, members: &[&str]| OpenBatch {
        pr: pr.into(),
        members: ids(members),
    };
    let asked = ids(&["dd-a", "dd-b"]);
    assert_eq!(
        edge::already_open(Some(&open("12", &["dd-b", "dd-a"])), &asked),
        Some("12".to_string())
    );
    assert_eq!(
        edge::already_open(Some(&open("", &["dd-a", "dd-b"])), &asked),
        None,
        "a record with no PR is no PR"
    );
    assert_eq!(
        edge::already_open(Some(&open("12", &["dd-a"])), &asked),
        None
    );
    assert_eq!(edge::already_open(None, &asked), None);
}

#[test_id(t4q6acv)]
#[test]
fn a_pr_adopted_before_its_open_answered_still_gets_its_shots_once() {
    use spira_runtime::tasks::a::batcher_local::Leg;
    let rc = RepoCarry {
        state: State::Opening,
        round_key: Some("dd-a:t1".into()),
        members: vec![("dd-a".into(), "t1".into())],
        base: "b1".into(),
        ..RepoCarry::default()
    };
    let carry = Carry {
        repos: [("deckdumpster".to_string(), rc)].into(),
    };
    let mut s = busy();
    let repo = s.repos.get_mut("deckdumpster").unwrap();
    repo.open_batch = Some(Batch {
        pr: 378,
        head: String::new(),
        members: vec!["dd-a".into()],
    });
    repo.in_flight = Some(vec![BATCH_OPEN.to_string()]);
    let (adopted, acts) = decide(&carry, &s);
    assert!(acts.iter().all(|a| a.effect != SHOTS), "{acts:?}");
    let (next, acts) = on_outcome(
        &adopted,
        BATCH_OPEN,
        true,
        r#"{"pr":"378","head":"h-round"}"#,
        &Leg::on("deckdumpster"),
        NOW,
    );
    assert_eq!(next, adopted);
    let shots: Vec<Leg> = acts
        .iter()
        .filter(|a| a.effect == SHOTS)
        .map(|a| serde_json::from_str(&a.input).unwrap())
        .collect();
    assert_eq!(
        shots
            .iter()
            .map(|l| (l.pr.as_str(), l.head.as_str()))
            .collect::<Vec<_>>(),
        [("378", "h-round")]
    );
}

#[test_id(twi5h39)]
#[test]
fn the_batch_open_runner_adopts_the_open_pr_without_asking_queue_for_another() {
    let d = testkit::TempDir::new("forge-edge-adopt");
    let (env, repo, leg) = forge_fixture(d.path());
    let open = batcher_cut::io::OpenBatch {
        pr: "378".into(),
        members: leg.members.clone(),
    };
    let opened = edge::open_or_adopt(&env, &repo, &leg, Some(&open)).unwrap();
    assert_eq!(
        (opened.pr.as_str(), opened.head.as_str()),
        ("378", leg.head.as_str())
    );
    assert!(
        !d.path().join("body").exists(),
        "queue was asked to open a second batch"
    );
    edge::open_or_adopt(&env, &repo, &leg, None).unwrap();
    assert!(
        d.path().join("body").exists(),
        "control: with none open, queue opens it"
    );
}

#[test_id(t9mjifz)]
#[test]
fn the_batch_open_runner_answers_pending_for_a_record_of_its_members_with_no_pr_yet() {
    let d = testkit::TempDir::new("forge-edge-pending");
    let (env, repo, leg) = forge_fixture(d.path());
    let open = batcher_cut::io::OpenBatch {
        pr: String::new(),
        members: leg.members.clone(),
    };
    let opened = edge::open_or_adopt(&env, &repo, &leg, Some(&open)).unwrap();
    assert!(
        !d.path().join("body").exists(),
        "queue was asked to open a second batch"
    );
    assert_eq!(
        serde_json::to_value(&opened).unwrap(),
        serde_json::json!({ "pr": "", "head": "", "pending": true })
    );
}

fn opening_round() -> Carry {
    let rc = RepoCarry {
        state: State::Opening,
        round_key: Some("dd-a:t1".into()),
        members: vec![("dd-a".into(), "t1".into())],
        ..RepoCarry::default()
    };
    Carry {
        repos: [("deckdumpster".to_string(), rc)].into(),
    }
}

#[test_id(tzua6ux)]
#[test]
fn a_pending_open_answer_keeps_the_round_opening_and_writes_no_verdict() {
    let leg = spira_runtime::tasks::a::batcher_local::Leg::on("deckdumpster");
    let (next, acts) = on_outcome(
        &opening_round(),
        BATCH_OPEN,
        true,
        r#"{"pending":true}"#,
        &leg,
        NOW,
    );
    assert_eq!(next, opening_round());
    assert!(acts.iter().all(|a| a.effect != VERDICT_WRITE), "{acts:?}");
}

#[test_id(tv94dw6)]
#[test]
fn a_round_waits_on_its_record_with_no_pr_until_it_gains_one_or_is_released() {
    let seen = |record: Option<Batch>| {
        // An empty pool: a forgotten round is not cut again in the same pass.
        let mut s = idle();
        let repo = s.repos.get_mut("deckdumpster").unwrap();
        repo.open_batch = record;
        repo.in_flight = Some(vec![]);
        decide(&opening_round(), &s).0
    };
    let record = |pr, member: &str| {
        Some(Batch {
            pr,
            head: String::new(),
            members: vec![member.into()],
        })
    };
    assert_eq!(
        seen(record(0, "dd-a")),
        opening_round(),
        "the record is waited for"
    );
    assert_eq!(
        seen(record(12, "dd-a")).repos["deckdumpster"].state,
        State::Open,
        "its PR is adopted"
    );
    // Released, the round is forgotten; a record of other members is then settled like any open batch.
    for (released, state) in [(None, State::Idle), (record(0, "dd-z"), State::Settling)] {
        let rc = seen(released.clone())
            .repos
            .get("deckdumpster")
            .cloned()
            .unwrap_or_default();
        assert_eq!((rc.state, rc.round_key), (state, None), "{released:?}");
    }
}

#[test_id(tm4d0ap)]
#[test]
fn a_forge_row_stored_mid_corpus_loads_as_idle() {
    for stored in ["Corpus", "Attributing"] {
        let json = format!(
            r#"{{"repos":{{"spira":{{"state":"{stored}","suites":true,"conflict_streaks":{{}},"leg":"spira.c1","leg_at_ms":5,"run":2,"round_key":"sp-a:t1","members":[["sp-a","t1"]]}}}}}}"#
        );
        let carry: Carry = serde_json::from_str(&json).unwrap_or_else(|e| panic!("{stored}: {e}"));
        assert_eq!(carry.repos["spira"].state, State::Idle, "{stored}");
        let (next, acts) = decide(
            &carry,
            &Snapshot {
                repos: [(
                    "spira".to_string(),
                    repo(vec![certified("sp-a", "t1"), certified("sp-b", "t2")]),
                )]
                .into(),
                ..idle()
            },
        );
        assert_eq!(
            next.repos["spira"].state,
            State::Assembling,
            "{stored}: cut afresh"
        );
        assert!(
            acts.iter().any(|a| a.effect == ASSEMBLE),
            "{stored}: {acts:?}"
        );
    }
}

#[test_id(t7ez7s7)]
#[test]
fn a_member_conflicting_two_cuts_running_is_withdrawn_with_what_the_cut_saw_of_it() {
    use spira_runtime::tasks::a::batcher_local::{Assembled, Leg};
    let detail = batcher_cut::io::MergeConflict {
        tip: "t1".into(),
        base: "b1".into(),
        base_files: vec!["shared.md".into()],
        ..Default::default()
    };
    let body = serde_json::to_string(&Assembled {
        conflicts: vec![("dd-a".into(), "t1".into())],
        details: [("dd-a".to_string(), detail.clone())].into(),
        ..Assembled::default()
    })
    .unwrap();
    let (mut carry, mut withdrawn) = (Carry::default(), Vec::new());
    for pool in [
        vec![certified("dd-a", "t1")],
        vec![certified("dd-a", "t1"), certified("dd-b", "t2")],
    ] {
        let snap = Snapshot {
            repos: [("deckdumpster".to_string(), repo(pool))].into(),
            ..idle()
        };
        let (cutting, acts) = decide(&carry, &snap);
        let leg: Leg = acts
            .iter()
            .find(|a| a.effect == ASSEMBLE)
            .map(|a| serde_json::from_str(&a.input).unwrap())
            .expect("a cut");
        let (next, acts) = on_outcome(&cutting, ASSEMBLE, true, &body, &leg, NOW);
        withdrawn.extend(
            acts.iter()
                .filter(|a| a.effect == WITHDRAW)
                .map(|a| serde_json::from_str::<Leg>(&a.input).unwrap()),
        );
        carry = next;
    }
    assert_eq!(withdrawn.len(), 1, "{withdrawn:?}");
    assert_eq!(
        (withdrawn[0].bead.as_str(), &withdrawn[0].conflict),
        ("dd-a", &detail)
    );
}
