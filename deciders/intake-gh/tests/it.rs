//! `intake.gh` through the scheduler's own call path: the task composed from its decider's
//! directory alone, the observe answered by a double, the state a handler journaled resumed on
//! the first turn, and the promoted record's close run as a store call on a served store.

use std::sync::Arc;

use deciders::intake_gh as gh;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{deliver_forge, names, registered, rig_of, times_asked, woken_by_forge, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const SLUG: &str = "org/repo";

fn snapshot(store: Vec<gh::KnownRef>, accept: Vec<gh::Accept>) -> String {
    let issue = gh::GhIssue {
        number: 6,
        title: "t".into(),
        body: "b".into(),
        author: "stranger".into(),
        is_pr: false,
        reopened: false,
    };
    serde_json::to_string(&gh::Snapshot {
        halted: false,
        targets: vec![gh::Target {
            slug: SLUG.into(),
            bead_repo: "brepo".into(),
            root_ok: true,
            existing_issues: Some(gh::ExistingIssues::File),
        }],
        store,
        now: 10_000,
        pages: [(SLUG.to_string(), gh::Pages::Issues(vec![issue]))].into(),
        accept,
        contributor_hidden: vec![],
        reopens: vec![],
        closed: vec![],
        offline: false,
        read: Default::default(),
        owes: false,
    })
    .unwrap()
}

fn untrusted() -> gh::KnownRef {
    gh::KnownRef {
        id: "sp-untrusted".into(),
        ext_ref: format!("github-untrusted:{SLUG}#6"),
        labels: vec![],
        state: "READY".into(),
        updated_at: 0,
    }
}

fn accepted() -> gh::Accept {
    gh::Accept { slug: SLUG.into(), number: 6, actor: Some("maint".into()), has_access: true, hidden: false, epic: Ok(None) }
}

type Told = Arc<std::sync::Mutex<Vec<Result<String, String>>>>;

fn rig(
    store: &LcStore,
    snapshot: String,
    told: Option<Told>,
) -> (TaskRig, String, runtime::event::EventKind, task_declaration::Declaration) {
    let given = Arc::new(Given::of(&[(gh::REFS, r#"{"items":[]}"#)]));
    let (declared, reg) = registered::<gh::Decide>(DECLARATION, ROW, &[]);
    let (rig, stream, tick) = rig_of(&declared, reg, given);
    let socket = store.socket().to_path_buf();
    let rig = rig
        .double(gh::OBSERVE, move |_| Ok(snapshot.clone()))
        .double(gh::FILE_WORK, |_| Ok("filed".into()))
        .double(gh::FILE_UNTRUSTED, |_| Ok("filed".into()))
        .double(gh::DIGEST, |_| Ok("sent".into()))
        .double(gh::UNVERIFIABLE, |_| Ok("sent".into()))
        .double(gh::PUBLISH, |_| Ok("published".into()))
        .double(decider::PUBLISH, |_| Ok(String::new()))
        .double("store.call", move |input| {
            if let Some(told) = &told {
                let said = store_call(&socket, FETCH_BOUND, input);
                told.lock().unwrap().push(said.clone());
                said
            } else {
                Ok(String::new())
            }
        });
    (rig, stream, tick, declared)
}

fn journaled(rig: &mut TaskRig, declared: &task_declaration::Declaration, maps: &[(&str, &str)]) {
    rig.journal
        .commit(&Turn {
            state: maps
                .iter()
                .map(|(map, numbers)| StateRow {
                    task: declared.name.clone(),
                    skey: runtime::rows::entry_key(map, SLUG),
                    value: format!(r#"{{"key":"{SLUG}","value":{numbers}}}"#),
                    at: 0,
                })
                .chain([StateRow {
                    task: declared.name.clone(),
                    skey: "asking".into(),
                    value: r#""none""#.into(),
                    at: 0,
                }])
                .collect(),
            tasks: [declared.name.clone()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
}

#[test_id(tg3r7ym)]
#[test]
fn the_task_registers_from_its_directory_alone_and_a_wake_observes_the_forge_and_files_the_untrusted_issue() {
    let store = LcStore::serving("gh-it");
    let (mut rig, stream, tick, declared) = rig(&store, snapshot(vec![], vec![]), None);
    assert_eq!(declared.stream.as_deref(), Some("task.intake.gh"));
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let asked = names(&rig);
    assert_eq!(&asked[..3], [gh::OBSERVE, gh::FILE_UNTRUSTED, gh::DIGEST], "{asked:?}");
}

#[test_id(tk4w9ep)]
#[test]
fn a_promoted_untrusted_record_the_handler_journaled_is_closed_by_a_store_call_the_served_store_runs_and_the_issue_filed_as_work() {
    let store = LcStore::serving("gh-promoted");
    let told = Told::default();
    let (mut rig, stream, tick, declared) = rig(&store, snapshot(vec![untrusted()], vec![accepted()]), Some(told.clone()));
    journaled(&mut rig, &declared, &[("seen", "[6]"), ("untrusted", "[6]")]);
    let (_, reg) = registered::<gh::Decide>(DECLARATION, ROW, &[]);
    rig.reopen(reg).expect("the runtime restarts");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let asked = names(&rig);
    assert_eq!(&asked[..3], [gh::OBSERVE, "store.call", gh::FILE_WORK], "{asked:?}");
    let argv = decider::store_argv(&rig.requested()[1].input).unwrap();
    assert_eq!(argv, ["close", "sp-untrusted", "--reason-file", "-", "--actor", "gh-intake"]);
    let said = told.lock().unwrap().clone();
    let refused = said[0].clone().unwrap_err();
    assert!(refused.contains("spira-lc close: sp-untrusted"), "the served store ran the close: {refused}");
}

#[test_id(tu8h2cn)]
#[test]
fn an_issue_already_seen_in_the_journal_is_not_filed_again_on_the_first_turn() {
    let store = LcStore::serving("gh-seen");
    let (mut rig, stream, tick, declared) = rig(&store, snapshot(vec![], vec![]), None);
    journaled(&mut rig, &declared, &[("seen", "[6]")]);
    let (_, reg) = registered::<gh::Decide>(DECLARATION, ROW, &[]);
    rig.reopen(reg).expect("the runtime restarts");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(names(&rig).first().map(String::as_str), Some(gh::OBSERVE));
    assert!(!names(&rig).contains(&gh::FILE_UNTRUSTED.to_string()), "{:?}", names(&rig));
}

fn woken() -> runtime::event::Registration {
    let (declared, reg) = registered::<gh::Decide>(DECLARATION, ROW, &[]);
    woken_by_forge::<gh::Decide>(&declared, reg, task_kernel::forge_of!(gh::Decide))
}

#[test_id(twzbh5n)]
#[test]
fn an_issue_delivery_whose_read_a_restart_cut_is_read_again_in_full() {
    let given = Arc::new(Given::of(&[(gh::REFS, r#"{"items":[]}"#)]));
    let (declared, _) = registered::<gh::Decide>(DECLARATION, ROW, &[]);
    let (rig, stream, tick) = rig_of(&declared, woken(), given);
    let said = snapshot(vec![], vec![]);
    let mut rig = rig
        .double(gh::OBSERVE, move |_| Ok(said.clone()))
        .with_sweep()
        .hanging(gh::OBSERVE);
    rig.declare(&declared.name, &stream, tick.clone());
    deliver_forge(&mut rig, "org/app", runtime::ForgeKind::Issue, 6);
    rig.advance(1_000).unwrap();
    assert_eq!(times_asked(&rig, gh::OBSERVE), 1, "{:?}", names(&rig));

    rig.reopen(woken()).expect("the runtime restarts");
    rig.declare(&declared.name, &stream, tick);
    rig.advance(1_000).unwrap();
    assert_eq!(times_asked(&rig, gh::OBSERVE), 2, "{:?}", names(&rig));
    let again = rig.requested().iter().filter(|q| q.name == gh::OBSERVE).nth(1).unwrap();
    let said: gh::ObserveIn = serde_json::from_str(&again.input).unwrap();
    assert!(!said.offline, "a whole read: {said:?}");
}
