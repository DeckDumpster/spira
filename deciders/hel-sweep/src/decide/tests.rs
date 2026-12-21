use decider::{Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Values};
use unit_model::{Exit, UnitHandle, UnitRan, UNIT_RAN};

use crate::hel_sweep::*;

const BUDGET_MS: u64 = 100_000;
const NOW: u64 = 1_000;

fn config() -> Config {
    let value = |k: &str| match k {
        BUDGET_KEY => "100",
        SUBMITTED_LABEL_KEY => "in-review",
        _ => "x",
    };
    Decide::configure(&Values::of(KEYS.iter().map(|k| (*k, value(k))))).unwrap()
}

fn asking(ids: &[&str]) -> Facts {
    let rows: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({ "bead_id": id, "state": "SUBMITTED", "holds": ["ask"] }))
        .collect();
    Facts {
        reads: [(ASKING.to_string(), serde_json::to_string(&rows).unwrap())].into(),
        ..Facts::default()
    }
}

fn turn_with(
    config: &Config,
    carried: &Carry,
    event: Event,
    now_ms: u64,
    facts: Result<&Facts, &str>,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event: &event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config,
    })
}

fn turn(carried: &Carry, event: Event, now_ms: u64) -> Decision<Carry> {
    turn_with(&config(), carried, event, now_ms, Ok(&asking(&[])))
}

fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
    Event::Answered {
        asked: Asked {
            name: name.into(),
            input: input.into(),
        },
        outcome,
    }
}

fn observed_event(s: &Snapshot) -> Event {
    answered(
        OBSERVE,
        "{}",
        Outcome::Succeeded(serde_json::to_string(s).unwrap()),
    )
}

fn observed_at(carried: &Carry, s: Snapshot, now_ms: u64) -> Decision<Carry> {
    turn(carried, observed_event(&s), now_ms)
}

fn observed(s: Snapshot) -> Decision<Carry> {
    observed_at(&Carry::default(), s, NOW)
}

fn ran(key: &str, exit: Exit) -> Event {
    let ran = UnitRan {
        handle: UnitHandle::of(NAME, key).unwrap(),
        exit,
        duration_ms: 0,
    };
    Event::Heard {
        tag: UNIT_RAN.into(),
        body: ran.event_kind().body,
    }
}

fn requests(d: &Decision<Carry>) -> Vec<&Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) | Effect::Probe(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn names(d: &Decision<Carry>) -> Vec<&str> {
    requests(d).iter().map(|r| r.name.as_str()).collect()
}

fn input_of<T: serde::de::DeserializeOwned>(d: &Decision<Carry>, name: &str) -> T {
    let r = requests(d)
        .into_iter()
        .find(|r| r.name == name)
        .unwrap_or_else(|| panic!("no {name} among {:?}", names(d)));
    serde_json::from_str(&r.input).unwrap()
}

fn branch(id: &str) -> Branch {
    Branch {
        id: id.into(),
        br: format!("spira/{id}"),
        tip: format!("tip-{id}"),
        ..Branch::default()
    }
}

fn on_base(id: &str) -> Branch {
    Branch {
        content_on_base: true,
        base_names: vec![id.into()],
        ..branch(id)
    }
}

fn bead(supersedes: &[&str], labels: &[&str]) -> Bead {
    Bead {
        labels: labels.iter().map(|s| s.to_string()).collect(),
        supersedes: supersedes.iter().map(|s| s.to_string()).collect(),
    }
}

fn snap(branches: Vec<Branch>, rows: &[(&str, &str)]) -> Snapshot {
    Snapshot {
        repo: "r".into(),
        base: Base {
            landref: "main".into(),
            sha: "base-sha".into(),
            ..Base::default()
        },
        branches,
        rows: rows
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        ..Snapshot::default()
    }
}

fn job_of(effect: &str, id: &str, tip: &str) -> (String, Job) {
    let br = format!("spira/{id}");
    let key = if effect == SEND {
        leg_key("r", &br, tip)
    } else {
        job_key(effect, "r", id)
    };
    let job = Job {
        effect: effect.into(),
        repo: "r".into(),
        id: id.into(),
        br,
        tip: tip.into(),
        close: effect == SEND,
        inputs: "in".into(),
    };
    (key, job)
}

fn acting(jobs: Vec<(String, Job)>) -> Carry {
    Carry {
        phase: Phase::Acting,
        pass: Some(Pass { started: NOW }),
        walk: Walk {
            repos_left: vec![],
            live: true,
        },
        jobs: jobs.into_iter().collect(),
        ..Carry::default()
    }
}

fn target(id: &str, tip: &str) -> String {
    serde_json::to_string(&Target {
        repo: "r".into(),
        id: id.into(),
        br: format!("spira/{id}"),
        tip: tip.into(),
        ..Target::default()
    })
    .unwrap()
}

fn leg_input(id: &str, tip: &str) -> String {
    serde_json::to_string(&Send {
        repo: "r".into(),
        id: id.into(),
        br: format!("spira/{id}"),
        tip: tip.into(),
        ..Send::default()
    })
    .unwrap()
}

#[test_id(tasil46)]
#[test]
fn a_wake_asks_for_the_observe_of_the_first_repository_handing_it_the_cursors_carried() {
    let carried = Carry {
        cursors: [("r".to_string(), "spira/m".to_string())].into(),
        ..Carry::default()
    };
    let d = turn(&carried, Event::Woke, NOW);
    assert_eq!(names(&d), [OBSERVE]);
    assert!(matches!(d.effects[0], Effect::Probe(_)));
    let asked: ObserveIn = input_of(&d, OBSERVE);
    assert_eq!(
        (asked.repo.as_str(), asked.cursors),
        ("", carried.cursors.clone())
    );
    assert_eq!((d.carry, d.next_wake_ms), (carried, None));
}

#[test_id(tsrpnzx)]
#[test]
fn a_branch_whose_content_is_on_the_base_is_sent_with_its_row_closed_and_a_pass_opened() {
    let d = observed(snap(vec![on_base("a")], &[("a", "SUBMITTED")]));
    assert_eq!(names(&d), [SEND]);
    let leg = &requests(&d)[0];
    assert_eq!(
        (leg.key.as_str(), leg.deadline_ms),
        ("r:spira/a:tip-a", 120_000)
    );
    let s: Send = input_of(&d, SEND);
    assert_eq!(
        (s.why.as_str(), s.caller.as_str(), s.proof, s.tip.as_str()),
        ("landed in main", "hel", false, "tip-a")
    );
    assert_eq!(d.carry.phase, Phase::Acting);
    assert_eq!(d.carry.pass, Some(Pass { started: NOW }));
    assert_eq!(d.carry.last_fired, Some(NOW));
    assert!(d.carry.jobs["r:spira/a:tip-a"].close);
    let done = turn(&d.carry, ran("r:spira/a:tip-a", Exit::Code(0)), 2_000);
    assert_eq!(names(&done), [CLOSE_ON_LAND, PRUNE]);
    let close = &requests(&done)[0];
    assert_eq!((close.key.as_str(), close.deadline_ms), ("a:tip-a", 5_000));
    let prune = &requests(&done)[1];
    assert_eq!((prune.key.as_str(), prune.deadline_ms), ("r:prune", 30_000));
    assert_eq!(done.carry.tally.sent, 1);
    assert_eq!(
        (
            done.carry.phase,
            done.carry.pass.clone(),
            done.carry.jobs.len()
        ),
        (Phase::Idle, None, 0)
    );
}

#[test_id(tz76mfa)]
#[test]
fn the_next_wake_is_the_open_passs_budget_end_after_an_observe_and_none_without_a_pass() {
    let opened = observed(snap(vec![on_base("a")], &[("a", "SUBMITTED")]));
    assert_eq!(opened.next_wake_ms, Some(NOW + BUDGET_MS));
    let idle = observed(snap(vec![branch("live")], &[("live", "WORKING")]));
    assert_eq!(idle.next_wake_ms, None);
}

#[test_id(tyrm919)]
#[test]
fn a_branch_ahead_of_the_base_is_sent_with_proof_only_with_a_commit_of_its_own_or_a_landed_row() {
    let own = Branch {
        ahead: 2,
        has_own_commit: true,
        base_names: vec![],
        ..on_base("own")
    };
    let bare = Branch {
        ahead: 2,
        base_names: vec![],
        ..on_base("bare")
    };
    let d = observed(snap(
        vec![own, bare.clone()],
        &[("own", "SUBMITTED"), ("bare", "SUBMITTED")],
    ));
    assert_eq!(names(&d), [SEND]);
    let s: Send = input_of(&d, SEND);
    assert_eq!((s.id.as_str(), s.proof), ("own", true));
    let landed = observed(snap(vec![bare], &[("bare", "LANDED")]));
    assert_eq!(names(&landed), [SEND]);
}

#[test_id(txm5aqp)]
#[test]
fn a_bead_the_store_lists_as_holding_an_ask_is_not_sent_and_with_the_list_unread_every_refusal_stands(
) {
    let s = snap(
        vec![on_base("a"), on_base("b")],
        &[("a", "SUBMITTED"), ("b", "SUBMITTED")],
    );
    let held = turn_with(
        &config(),
        &Carry::default(),
        observed_event(&s),
        NOW,
        Ok(&asking(&["a"])),
    );
    let sent: Send = input_of(&held, SEND);
    assert_eq!((names(&held).len(), sent.id.as_str()), (1, "b"));
    let refused = Carry {
        refused: [("r:spira/b".to_string(), "moved|-|elsewhere".to_string())].into(),
        ..Carry::default()
    };
    let unread = turn_with(
        &config(),
        &refused,
        observed_event(&s),
        NOW,
        Err("store down"),
    );
    let sent: Send = input_of(&unread, SEND);
    assert_eq!((names(&unread).len(), sent.id.as_str()), (1, "a"));
    assert_eq!(unread.carry.tally.refused, 1);
}

#[test_id(tjwvwiq)]
#[test]
fn a_round_branch_and_a_held_bead_are_skipped_whatever_their_disposition() {
    let mut s = snap(
        vec![on_base("round-1"), on_base("held"), on_base("free")],
        &[("held", "SUBMITTED"), ("free", "SUBMITTED")],
    );
    s.holders.insert("held".into(), "pid".into());
    let d = observed(s);
    let sent: Send = input_of(&d, SEND);
    assert_eq!((names(&d).len(), sent.id.as_str()), (1, "free"));
}

#[test_id(tln135c)]
#[test]
fn a_branch_with_no_bead_a_terminal_row_or_unproven_commits_under_a_landed_row_is_archived() {
    let unproven = Branch {
        cherry_unapplied: 1,
        ..branch("u")
    };
    let d = observed(snap(vec![unproven], &[("u", "LANDED")]));
    assert_eq!(names(&d), [ARCHIVE]);
    assert_eq!(requests(&d)[0].deadline_ms, 30_000);
    assert_eq!(d.carry.jobs[&job_key(ARCHIVE, "r", "u")].effect, ARCHIVE);
    for (id, rows) in [("none", vec![]), ("d", vec![("d", "DROPPED")])] {
        assert_eq!(names(&observed(snap(vec![branch(id)], &rows))), [ARCHIVE]);
    }
    let by_subject = Branch {
        cherry_unapplied: 1,
        landed_by_subject: true,
        ..branch("s")
    };
    let other_pr = observed(snap(
        vec![branch("a"), by_subject],
        &[("a", "LANDED"), ("s", "LANDED")],
    ));
    assert_eq!(names(&other_pr), [SEND, SEND]);
    let live = observed(snap(vec![branch("live")], &[("live", "WORKING")]));
    assert_eq!((live.effects, live.carry), (vec![], Carry::default()));
}

#[test_id(tj0ywez)]
#[test]
fn an_archive_read_back_chains_the_send_of_the_parked_branch() {
    let busy = acting(vec![job_of(ARCHIVE, "a", "t1")]);
    let d = turn(
        &busy,
        answered(
            ARCHIVE,
            &target("a", "t1"),
            Outcome::Succeeded(job_key(ARCHIVE, "r", "a")),
        ),
        2_000,
    );
    assert_eq!(names(&d), [SEND]);
    let s: Send = input_of(&d, SEND);
    assert_eq!(
        (s.why.as_str(), s.caller.as_str(), s.proof),
        ("archived", "archived", false)
    );
    assert!(!d.carry.jobs["r:spira/a:t1"].close);
    assert!(!d.carry.jobs.contains_key(&job_key(ARCHIVE, "r", "a")));
}

#[test_id(tqxxqwl)]
#[test]
fn a_superseded_branch_is_kept_while_its_item_is_open_and_reaped_without_closing_its_row_after() {
    let mut s = snap(vec![branch("a")], &[("a", "WORKING")]);
    s.beads.insert("a".into(), bead(&["b"], &[]));
    assert_eq!(observed(s.clone()).effects, vec![]);
    s.rows.insert("a".into(), "SUPERSEDED".into());
    let reaped = observed(s);
    assert_eq!(names(&reaped), [SEND]);
    assert!(!reaped.carry.jobs["r:spira/a:tip-a"].close);
    let done = turn(&reaped.carry, ran("r:spira/a:tip-a", Exit::Code(0)), 2_000);
    assert_eq!(names(&done), [PRUNE]);
}

#[test_id(tq7m2vr)]
#[test]
fn an_open_items_branch_on_the_base_is_kept_until_the_land_ref_names_it() {
    let empty = Branch {
        content_on_base: true,
        worktree: Some("trees/a".into()),
        ..branch("a")
    };
    for state in ["READY", "REWORK", "SUBMITTED"] {
        let d = observed(snap(vec![empty.clone()], &[("a", state)]));
        assert_eq!(d.effects, vec![], "{state}");
    }
    let named = observed(snap(vec![on_base("a")], &[("a", "READY")]));
    assert_eq!(names(&named), [SEND]);
}

#[test_id(tz4c9kh)]
#[test]
fn an_orphaned_worktree_of_an_open_item_and_any_item_whose_row_is_unread_are_kept() {
    let mut s = snap(vec![], &[("o", "READY")]);
    s.orphans.push(Orphan {
        id: "o".into(),
        path: "trees/o".into(),
        br: "spira/o".into(),
    });
    assert_eq!(observed(s).effects, vec![]);
    let mut unread = snap(vec![on_base("a")], &[]);
    unread.inputs_unread = true;
    assert_eq!(observed(unread).effects, vec![]);
}

#[test_id(toxxuwf)]
#[test]
fn a_submitted_branch_whose_merged_pr_head_is_its_tip_is_reaped_and_a_different_head_keeps_it() {
    let merged = Branch {
        pr_merged_tip: Some("tip-m".into()),
        ..branch("m")
    };
    let other = Branch {
        pr_merged_tip: Some("elsewhere".into()),
        ..branch("o")
    };
    let mut s = snap(vec![merged, other], &[("m", "WORKING"), ("o", "WORKING")]);
    s.beads.insert("m".into(), bead(&[], &["in-review"]));
    s.beads.insert("o".into(), bead(&[], &["in-review"]));
    let d = observed(s);
    let sent: Send = input_of(&d, SEND);
    assert_eq!((names(&d).len(), sent.id.as_str()), (1, "m"));
    assert!(d.carry.jobs["r:spira/m:tip-m"].close);
}

#[test_id(tgf8nxw)]
#[test]
fn an_orphaned_worktree_is_freed_unless_its_bead_is_held_and_its_refusal_charges_no_branch() {
    let mut s = snap(vec![], &[]);
    s.orphans = ["o1", "o2"]
        .map(|id| Orphan {
            id: id.into(),
            path: format!("trees/{id}"),
            br: format!("spira/{id}"),
        })
        .to_vec();
    s.holders.insert("o2".into(), "pid".into());
    let d = observed(s);
    assert_eq!(names(&d), [ORPHAN_WORKTREE]);
    assert_eq!(requests(&d)[0].deadline_ms, 120_000);
    let t: Target = input_of(&d, ORPHAN_WORKTREE);
    assert_eq!((t.id.as_str(), t.path.as_str()), ("o1", "trees/o1"));
    let refused = turn(
        &d.carry,
        answered(
            ORPHAN_WORKTREE,
            &target("o1", ""),
            Outcome::Failed("exists".into()),
        ),
        2_000,
    );
    assert_eq!(
        (refused.carry.tally.failed, refused.carry.refused.len()),
        (1, 0)
    );
    assert_eq!(names(&refused), [PRUNE]);
}

#[test_id(tk437oy)]
#[test]
fn a_refused_job_is_counted_and_not_planned_again_until_its_tip_moves() {
    let busy = acting(vec![job_of(SEND, "a", "tip-a")]);
    let failed = turn(&busy, ran("r:spira/a:tip-a", Exit::Code(1)), 2_000);
    assert_eq!(failed.carry.tally.failed, 1);
    assert_eq!(
        failed.carry.refused.get("r:spira/a").map(String::as_str),
        Some("in")
    );
    let queued = turn(&busy, ran("r:spira/a:tip-a", Exit::Code(2)), 2_000);
    assert_eq!(
        (
            queued.carry.tally.sent,
            queued.carry.tally.failed,
            queued.carry.refused.len()
        ),
        (0, 0, 0)
    );
    let held = Carry {
        refused: [("r:spira/a".to_string(), "tip-a|-|base-sha".to_string())].into(),
        ..Carry::default()
    };
    let unmoved = observed_at(&held, snap(vec![on_base("a")], &[]), 3_000);
    assert_eq!((names(&unmoved).len(), unmoved.carry.tally.refused), (0, 1));
    let moved = Branch {
        tip: "tip-new".into(),
        ..on_base("a")
    };
    let again = observed_at(&held, snap(vec![moved], &[]), 3_000);
    assert_eq!(names(&again), [SEND]);
    let cleared = turn(&again.carry, ran("r:spira/a:tip-new", Exit::Code(0)), 4_000);
    assert!(cleared.carry.refused.is_empty());
}

#[test_id(txdqchb)]
#[test]
fn a_send_that_started_waits_for_its_unit_and_one_refused_or_lost_is_charged_to_its_branch() {
    let busy = acting(vec![job_of(SEND, "a", "t1")]);
    let started = turn(
        &busy,
        answered(
            SEND,
            &leg_input("a", "t1"),
            Outcome::Succeeded("unit".into()),
        ),
        2_000,
    );
    assert_eq!((names(&started).len(), started.carry.jobs.len()), (0, 1));
    for outcome in [
        Outcome::Failed("refused".into()),
        Outcome::TimedOut {
            lost_at_restart: true,
        },
    ] {
        let d = turn(&busy, answered(SEND, &leg_input("a", "t1"), outcome), 2_000);
        assert_eq!(d.carry.tally.failed, 1);
        assert!(d.carry.refused.contains_key("r:spira/a"));
        assert_eq!(names(&d), [PRUNE]);
    }
    let two = acting(vec![job_of(ARCHIVE, "a", "t1"), job_of(ARCHIVE, "b", "t2")]);
    let unnamed = turn(
        &two,
        answered(ARCHIVE, "not json", Outcome::Failed("?".into())),
        2_000,
    );
    assert_eq!(
        (
            unnamed.carry.tally.failed,
            unnamed.carry.jobs.len(),
            unnamed.carry.refused.len()
        ),
        (1, 1, 0)
    );
}

#[test_id(ti61ovq)]
#[test]
fn an_observe_that_plans_nothing_walks_on_to_the_next_repository_with_an_observe() {
    let mut s = snap(vec![], &[]);
    s.repos = vec!["next".into(), "after".into()];
    let d = observed(s);
    assert_eq!(d.carry, Carry::default());
    assert_eq!(names(&d), [OBSERVE]);
    assert!(matches!(d.effects[0], Effect::Probe(_)));
    let asked: ObserveIn = input_of(&d, OBSERVE);
    assert_eq!(asked.repo, "next");
}

#[test_id(tutyz9q)]
#[test]
fn a_cut_observe_parks_the_cursor_on_its_last_branch_and_the_walk_continues_in_its_own_repository()
{
    let mut s = snap(
        vec![branch("live"), on_base("a")],
        &[("live", "WORKING"), ("a", "SUBMITTED")],
    );
    s.repos = vec!["next".into()];
    s.cut_at = "spira/a".into();
    let d = observed(s);
    assert_eq!(d.carry.walk.repos_left, ["r", "next"]);
    assert!(d.carry.walk.live);
    assert_eq!(d.carry.cursors["r"], "spira/a");
    let done = turn(&d.carry, ran("r:spira/a:tip-a", Exit::Code(0)), 2_000);
    assert_eq!(names(&done), [CLOSE_ON_LAND, PRUNE, OBSERVE]);
    let prune: Target = input_of(&done, PRUNE);
    assert_eq!(prune.after, "spira/a");
    let asked: ObserveIn = input_of(&done, OBSERVE);
    assert_eq!(
        (asked.repo.as_str(), asked.cursors["r"].as_str()),
        ("r", "spira/a")
    );
    assert_eq!(done.carry.walk.repos_left, ["next"]);
}

#[test_id(taizyq8)]
#[test]
fn the_cursor_moves_forward_on_a_started_send_and_a_walked_one_is_cleared_by_the_prune() {
    let mut busy = acting(vec![job_of(SEND, "m", "t1")]);
    busy.cursors.insert("r".into(), "spira/z".into());
    let behind = turn(
        &busy,
        answered(
            SEND,
            &leg_input("m", "t1"),
            Outcome::Succeeded("unit".into()),
        ),
        2_000,
    );
    assert_eq!(behind.carry.cursors["r"], "spira/z");
    busy.cursors.clear();
    let started = turn(
        &busy,
        answered(
            SEND,
            &leg_input("m", "t1"),
            Outcome::Succeeded("unit".into()),
        ),
        2_000,
    );
    assert_eq!(started.carry.cursors["r"], "spira/m");
    let pruned = |unwalked: bool| {
        let answer = Pruned {
            repo: "r".into(),
            after: "spira/m".into(),
            unwalked,
        };
        let body = serde_json::to_string(&answer).unwrap();
        turn(
            &started.carry,
            answered(PRUNE, "{}", Outcome::Succeeded(body)),
            3_000,
        )
    };
    assert!(pruned(false).carry.cursors.is_empty());
    assert_eq!(pruned(true).carry.cursors["r"], "spira/m");
}

#[test_id(tozoixl)]
#[test]
fn a_resumed_repository_with_nothing_left_to_act_on_clears_its_cursor() {
    let carried = Carry {
        cursors: [("r".to_string(), "spira/c".to_string())].into(),
        ..Carry::default()
    };
    let mut s = snap(vec![branch("live")], &[("live", "WORKING")]);
    s.resumed_after = "spira/c".into();
    let d = observed_at(&carried, s, NOW);
    assert!(d.carry.cursors.is_empty());
}

#[test_id(twdeq21)]
#[test]
fn a_halted_world_or_an_observe_while_acts_are_unanswered_changes_nothing() {
    let busy = acting(vec![job_of(ARCHIVE, "a", "t")]);
    let unanswered = observed_at(&busy, snap(vec![on_base("z")], &[]), 2_000);
    assert_eq!(
        (unanswered.effects, unanswered.carry),
        (vec![], busy.clone())
    );
    let halted = Snapshot {
        halted: true,
        ..Snapshot::default()
    };
    let idle = Carry {
        last_fired: Some(3),
        ..Carry::default()
    };
    let still = observed_at(&idle, halted, 9);
    assert_eq!((still.effects, still.carry), (vec![], idle.clone()));
    let free = observed_at(&idle, snap(vec![on_base("z")], &[]), 9);
    assert_eq!(names(&free), [SEND]);
}

#[test_id(txiaher)]
#[test]
fn an_answer_no_job_awaits_is_refused_in_a_pass_and_one_after_the_pass_or_of_another_unit_is_ignored(
) {
    let busy = acting(vec![job_of(SEND, "a", "t1")]);
    let stray = turn(
        &busy,
        answered(
            ARCHIVE,
            &target("x", "t"),
            Outcome::Succeeded(String::new()),
        ),
        2_000,
    );
    assert_eq!((stray.effects, stray.carry), (vec![], busy.clone()));
    let foreign = Event::Heard {
        tag: UNIT_RAN.into(),
        body: UnitRan {
            handle: UnitHandle::of("another", "k").unwrap(),
            exit: Exit::Code(0),
            duration_ms: 0,
        }
        .event_kind()
        .body,
    };
    assert_eq!(turn(&busy, foreign, 2_000).carry, busy);
    let late = turn(
        &Carry::default(),
        answered(
            ARCHIVE,
            &target("a", "t1"),
            Outcome::Succeeded(String::new()),
        ),
        2_000,
    );
    assert_eq!(late.carry, Carry::default());
    let mine = turn(&busy, ran("r:spira/a:t1", Exit::Code(0)), 2_000);
    assert_eq!(names(&mine), [CLOSE_ON_LAND, PRUNE]);
}

#[test_id(ta0w9tn)]
#[test]
fn the_end_of_a_passs_budget_stops_its_effects_counts_a_late_failure_and_wakes_at_once() {
    let busy = acting(vec![job_of(SEND, "a", "t1")]);
    let spent = turn(&busy, ran("r:spira/a:t1", Exit::Code(1)), NOW + BUDGET_MS);
    assert!(names(&spent).is_empty());
    assert_eq!(
        (
            spent.carry.phase,
            spent.carry.pass.is_some(),
            spent.carry.tally.failed
        ),
        (Phase::BudgetSpent, false, 1)
    );
    assert!(spent.carry.refused.contains_key("r:spira/a"));
    assert_eq!(spent.next_wake_ms, Some(NOW + BUDGET_MS));
    let inside = turn(
        &busy,
        ran("r:spira/a:t1", Exit::Code(0)),
        NOW + BUDGET_MS - 1,
    );
    assert_eq!(
        (inside.carry.tally.sent, inside.carry.phase),
        (1, Phase::Idle)
    );
    let forgotten = turn(
        &busy,
        answered(PRUNE, "{}", Outcome::Succeeded(String::new())),
        NOW + 2 * BUDGET_MS,
    );
    assert_eq!(
        (forgotten.carry.phase, forgotten.next_wake_ms),
        (Phase::Idle, None)
    );
}

#[test_id(tuj4zzt)]
#[test]
fn a_budget_that_is_not_positive_seconds_is_refused_by_the_turn_in_a_pass_and_not_at_start() {
    let config = Decide::configure(&Values::of(
        KEYS.iter()
            .map(|k| (*k, if *k == BUDGET_KEY { "0" } else { "x" })),
    ))
    .unwrap();
    assert!(config
        .budget_ms
        .as_ref()
        .unwrap_err()
        .contains("positive whole number"));
    let busy = acting(vec![job_of(ARCHIVE, "a", "t1")]);
    let refused = turn_with(
        &config,
        &busy,
        answered(
            ARCHIVE,
            &target("a", "t1"),
            Outcome::Succeeded(String::new()),
        ),
        5,
        Ok(&Facts::default()),
    );
    assert_eq!(refused.carry, busy);
    let idle = turn_with(
        &config,
        &Carry::default(),
        observed_event(&snap(vec![branch("n")], &[])),
        5,
        Ok(&asking(&[])),
    );
    assert_eq!(names(&idle), [ARCHIVE]);
}

#[test_id(t3ylgcn)]
#[test]
fn a_change_to_the_walk_or_the_tally_alone_is_handed_on_unjournaled() {
    let mut busy = acting(vec![job_of(ARCHIVE, "a", "t1"), job_of(ARCHIVE, "b", "t2")]);
    busy.walk.repos_left = vec!["x".into()];
    let kept = persisted(&busy);
    assert_eq!(
        (kept.walk.clone(), kept.tally.clone()),
        (Walk::default(), Tally::default())
    );
    let failed = turn(
        &busy,
        answered(ARCHIVE, "not json", Outcome::Failed("?".into())),
        2_000,
    );
    assert!(!failed.effects.contains(&Effect::CarryUnjournaled));
    let mut walking = acting(vec![]);
    walking.walk.repos_left = vec!["x".into(), "y".into()];
    let mut s = snap(vec![], &[]);
    s.repos = vec!["y".into()];
    let walked = observed_at(&walking, s, 2_000);
    assert_eq!(names(&walked), [OBSERVE]);
    assert!(walked.effects.contains(&Effect::CarryUnjournaled));
}

#[test_id(to04xht)]
#[test]
fn the_decider_declares_the_store_read_of_live_rows_holding_an_ask_and_hears_unit_ends() {
    let decide = Decide::default();
    let asks = decide.declares();
    assert!(
        matches!(asks, [decider::Ask::Read { fact, argv }]
            if fact == ASKING && argv.len() == 4),
        "{asks:?}"
    );
    assert_eq!(Decide::HEARS, [UNIT_RAN]);
    assert_eq!(Decide::min_gap_ms(&config()), MIN_GAP_MS);
    let d = turn(
        &acting(vec![job_of(SEND, "a", "t1")]),
        ran("r:spira/a:t1", Exit::Code(0)),
        2_000,
    );
    assert_eq!(names(&d), [CLOSE_ON_LAND, PRUNE]);
}

#[test_id(t8ginhk)]
#[test]
fn a_pull_request_delivery_is_carried_to_the_observe_until_that_repository_answers() {
    let delivered = vec![format!("{PULL_REQUEST_DELIVERY}acme/widgets")];
    let woke = Decide::default().decide(&Input {
        event: &Event::Woke,
        now_ms: NOW,
        facts: Ok(&asking(&[])),
        delivered: &delivered,
        carried: &Carry::default(),
        config: &config(),
    });
    let Effect::Probe(asked) = &woke.effects[0] else {
        panic!("{:?}", woke.effects)
    };
    let input: ObserveIn = serde_json::from_str(&asked.input).unwrap();
    assert_eq!(input.pulled, ["acme/widgets".to_string()].into());
    let answered = observed_at(
        &woke.carry,
        Snapshot {
            repo: "widgets".into(),
            forge: "acme/gadgets".into(),
            ..Snapshot::default()
        },
        NOW,
    );
    assert!(answered.carry.pulled.contains("acme/widgets"));
    let answered = observed_at(
        &woke.carry,
        Snapshot {
            repo: "widgets".into(),
            forge: "acme/widgets".into(),
            ..Snapshot::default()
        },
        NOW,
    );
    assert!(answered.carry.pulled.is_empty());
}

#[test_id(t02frin)]
#[test]
fn the_key_the_engine_hears_for_a_pull_request_names_its_repository_to_the_decider() {
    let key =
        runtime::engine::forge_delivery(runtime::event::ForgeKind::PullRequest, "acme/widgets");
    assert_eq!(
        key.strip_prefix(PULL_REQUEST_DELIVERY),
        Some("acme/widgets")
    );
}

#[test_id(t0pn42q)]
#[test]
fn a_delivery_for_a_repository_no_observe_names_is_dropped_when_the_pass_ends() {
    let carried = Carry {
        pulled: ["acme/unregistered".to_string()].into(),
        ..acting(vec![])
    };
    let d = observed_at(
        &carried,
        Snapshot {
            repo: "widgets".into(),
            forge: "acme/widgets".into(),
            ..Snapshot::default()
        },
        NOW,
    );
    assert!(d.carry.pulled.is_empty(), "{:?}", d.carry.pulled);
}
