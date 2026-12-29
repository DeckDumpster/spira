//! `sift` through the scheduler's own call path: the task composed from its decider's directory
//! alone, woken by the causes it declares, the pool handed to it as the fact it declares, and the
//! requests it asks for: the plain writes as store calls a served store answers, the rest for
//! the program that runs them.

use std::sync::Arc;

use deciders::sift;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");

fn repo(ids: &[(&str, &str)]) -> sift::Repo {
    let row = |id: &str, tip: &str| sift::PoolRow {
        id: id.into(),
        state: "SUBMITTED".into(),
        version: 2,
        tip: tip.into(),
        ..sift::PoolRow::default()
    };
    sift::Repo {
        rows: ids.iter().map(|(id, tip)| row(id, tip)).collect(),
        branch_tips: ids
            .iter()
            .map(|(i, t)| (i.to_string(), t.to_string()))
            .collect(),
        items: ids
            .iter()
            .map(|(i, _)| (i.to_string(), "plain".to_string()))
            .collect(),
        candidates: ids
            .iter()
            .enumerate()
            .map(|(n, (id, _))| {
                let c = sift::Candidate {
                    base: "base1".into(),
                    patch_id: Some(format!("patch{n}")),
                    ..sift::Candidate::default()
                };
                (id.to_string(), c)
            })
            .collect(),
        identity_pages: Some(vec![]),
        fetched: true,
        read_at_ms: 1,
        ..sift::Repo::default()
    }
}

fn snapshot(repo: sift::Repo) -> String {
    serde_json::to_string(&sift::Snapshot {
        repos: [("repo".to_string(), repo)].into(),
    })
    .unwrap()
}

/// A repository whose one candidate is stacked on a prerequisite in rework: its send-back is
/// filed after its evidence note.
fn conflicting() -> sift::Repo {
    let mut repo = repo(&[("sp-one", "t1")]);
    repo.candidates.get_mut("sp-one").unwrap().stacked_on = vec!["pre".into()];
    repo.prereq_state.insert("pre".into(), "REWORK".into());
    repo
}

fn composed(observed: String) -> (TaskRig, String, runtime::event::EventKind) {
    let given = Arc::new(Given::of(&[(sift::POOL, "[]")]));
    let (declared, reg) = registered::<sift::Decide>(DECLARATION, ROW, &[]);
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let rig = rig.double(sift::OBSERVE, move |_| Ok(observed.clone()));
    (rig, stream, tick)
}

#[test_id(tz4ep8c)]
#[test]
fn the_task_registers_from_its_directory_alone_and_its_tick_asks_for_the_observe_and_a_clean_candidates_pass(
) {
    let (declared, reg) = registered::<sift::Decide>(DECLARATION, ROW, &[]);
    assert_eq!(declared.name, sift::NAME);
    assert_eq!(declared.stream.as_deref(), Some(sift::STREAM));
    let given = Arc::new(Given::of(&[(sift::POOL, "[]")]));
    let (rig, stream, tick) = rig_of(&declared, reg, given.clone());
    let observed = snapshot(repo(&[("a", "t1")]));
    let mut rig = rig
        .double(sift::OBSERVE, move |_| Ok(observed.clone()))
        .double(sift::RECORD_PASS, |_| Ok("sifted a".into()));
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(names(&rig), [sift::OBSERVE, sift::RECORD_PASS]);
    let asked = given.asked.lock().unwrap().clone();
    assert!(
        asked
            .iter()
            .any(|a| matches!(a, decider::Ask::Read { fact, .. } if fact == sift::POOL)),
        "the pool is declared: {asked:?}"
    );
}

#[test_id(tn8uc5d)]
#[test]
fn a_note_the_served_store_refuses_holds_the_send_back_and_one_it_accepts_releases_it_to_the_program(
) {
    let store = LcStore::serving("sift-note-it");
    store.ok(&["create-bead", "sp-one", "--repo", "spira", "--ready"]);
    let (rig, stream, tick) = composed(snapshot(conflicting()));
    let socket = store.socket().to_path_buf();
    let mut rig = rig.double(decider::STORE_CALL, move |input| {
        store_call(&socket, FETCH_BOUND, input)
    });
    rig.tick(&stream, tick).expect("the tick runs");
    let note = rig
        .requested()
        .iter()
        .find(|r| r.name == decider::STORE_CALL)
        .expect("the note is a store call");
    assert_eq!(
        decider::store_argv(&note.input).unwrap(),
        ["work", "sp-one", "note", "-", "--writer", "sift"]
    );
    assert_eq!(
        names(&rig),
        [sift::OBSERVE, decider::STORE_CALL],
        "the store has no content writer here and refuses the note, so no send-back is asked"
    );
    let failed = rig
        .journaled()
        .iter()
        .filter(|e| e.kind.tag == "effect.failed")
        .count();
    assert_eq!(failed, 1);

    let (rig, stream, tick) = composed(snapshot(conflicting()));
    let mut rig = rig
        .double(decider::STORE_CALL, |_| Ok("noted".into()))
        .double(sift::SEND_BACK, |_| Ok("sent sp-one back".into()));
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        names(&rig),
        [sift::OBSERVE, decider::STORE_CALL, sift::SEND_BACK],
        "{:?}",
        rig.requested()
    );
}

#[test_id(tr3hb7m)]
#[test]
fn two_candidates_with_one_patch_ask_for_the_later_one_closed_under_the_earlier_as_a_store_call() {
    let mut twins = repo(&[("a", "t1"), ("b", "t2")]);
    twins.candidates.get_mut("b").unwrap().patch_id = Some("patch0".into());
    let (rig, stream, tick) = composed(snapshot(twins));
    let mut rig = rig
        .double(decider::STORE_CALL, |_| Ok("closed".into()))
        .double(sift::RECORD_PASS, |_| Ok("sifted".into()));
    rig.tick(&stream, tick).expect("the tick runs");
    let close = rig
        .requested()
        .iter()
        .find(|r| r.name == decider::STORE_CALL)
        .expect("the supersede is a store call");
    assert_eq!(
        decider::store_argv(&close.input).unwrap(),
        [
            "close",
            "b",
            "--reason-file",
            "-",
            "--actor",
            "sift",
            "--superseded-by",
            "a"
        ]
    );
    assert_eq!(
        decider::store_body(&close.input).as_deref(),
        Some("Sift: identical patch (patch-id) to a.")
    );
}

#[test_id(tg5ya1w)]
#[test]
fn what_the_earlier_release_journaled_is_resumed_so_a_send_back_already_made_is_not_noted_again() {
    let observed = snapshot(conflicting());
    let (mut fresh, stream, tick) = composed(observed.clone());
    fresh.tick(&stream, tick.clone()).expect("the tick runs");
    assert!(
        names(&fresh).contains(&decider::STORE_CALL.to_string()),
        "{:?}",
        names(&fresh)
    );

    let (mut rig, _, _) = composed(observed.clone());
    let (declared, reg) = registered::<sift::Decide>(DECLARATION, ROW, &[]);
    let row = |skey: String, value: serde_json::Value| StateRow {
        task: declared.name.clone(),
        skey,
        value: value.to_string(),
        at: 0,
    };
    let sent = sift::Attempt {
        repo: "repo".into(),
        tip: "t1".into(),
        base: "base1".into(),
        outcome: sift::Outcome::Applied,
        noted: true,
    };
    rig.journal
        .commit(&Turn {
            state: vec![
                row(
                    runtime::rows::entry_key("beads", "sp-one"),
                    serde_json::json!({"key": "sp-one", "value": (sift::Sifted::SentBack(1), "t1")}),
                ),
                row(
                    runtime::rows::entry_key("sent", "sp-one"),
                    serde_json::json!({"key": "sp-one", "value": sent}),
                ),
            ],
            tasks: [declared.name.clone()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(reg).expect("the runtime restarts");
    let mut rig = rig.double(sift::OBSERVE, move |_| Ok(observed.clone()));
    rig.tick(&stream, tick).expect("the tick runs");
    assert_eq!(
        names(&rig),
        [sift::OBSERVE],
        "nothing is noted or sent twice"
    );
}
