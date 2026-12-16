//! `duties` through the scheduler's own call path: the task composed from its decider's directory
//! alone, the engine fetching the open duties from a served `spira-lc` store, and the marks it
//! asks for run on that store as the plain control-store write they are.

use std::sync::Arc;

use deciders::duties as duties;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND};
use testkit::lc_store::LcStore;

use super::{names, registered, rig_of, Given};

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const FAR: &str = "4102444800";

fn served(store: &LcStore, releases: &str) -> (TaskRig, String, runtime::event::EventKind) {
    let (declared, reg) = registered::<duties::Decide>(DECLARATION, ROW, &[("SPIRA_RELEASES", releases), ("SPIRA_HOME_REPO_SHIPS_RELEASE", "true")]);
    let socket = store.socket().to_path_buf();
    let facts = StoreFacts { lc_socket: socket.clone(), bound: FETCH_BOUND };
    let (rig, stream, tick) = rig_of(&declared, reg, Arc::new(Given::default()));
    let rig = rig
        .with_facts(Arc::new(facts))
        .double("store.call", move |input| store_call(&socket, FETCH_BOUND, input))
        .double(duties::MAIL, |_| Ok("sent".into()))
        .double(decider::PUBLISH, |_| Ok(String::new()))
        .double(duties::RELEASE, |_| Ok("{}".into()));
    (rig, stream, tick)
}

fn duty(store: &LcStore, deadline: &str, condition: &str) -> String {
    let made = store.ok(&[
        "create-duty", "--owner", "o", "--deadline", deadline, "--text", "do it", "--item", "it", "--when", condition,
    ]);
    serde_json::from_str::<serde_json::Value>(&made).unwrap()["duty_id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test_id(tdu6s0e)]
#[test]
fn the_task_registers_from_its_directory_alone_and_its_marks_are_store_calls_a_served_store_answers() {
    let store = LcStore::serving("duties-it");
    let idle = duty(&store, FAR, "fleet-idle");
    let late = duty(&store, "0", "release-active=none");
    let (mut rig, stream, tick) = served(&store, "releases-here");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let asked = names(&rig);
    assert_eq!(asked.iter().filter(|n| *n == "store.call").count(), 2, "{asked:?}");
    assert!(asked.contains(&duties::MAIL.to_string()), "an overdue duty is mailed: {asked:?}");
    let listed = store.ok(&["list-duties"]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str::<serde_json::Value>(&listed).unwrap()["duties"].as_array().unwrap().clone();
    let state = |id: &str| rows.iter().find(|d| d["duty_id"] == id).cloned().unwrap();
    assert_eq!(state(&idle)["state"], "DUE");
    assert_eq!(state(&late)["overdue"], true);
}

#[test_id(tq3m8yw)]
#[test]
fn a_mark_the_store_refuses_is_answered_as_a_failure_and_asks_for_nothing_more() {
    let store = LcStore::serving("duties-refused");
    let idle = duty(&store, FAR, "fleet-idle");
    store.ok(&["mark-duty", &idle, "--as", "due"]);
    let (mut rig, stream, tick) = served(&store, "releases-here");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert!(!names(&rig).contains(&duties::MAIL.to_string()), "{:?}", names(&rig));
}

#[test_id(tycq07y)]
#[test]
fn an_overdue_duty_is_mailed_only_when_it_is_neither_the_concierges_nor_owed_to_the_operator() {
    let store = LcStore::serving("duties-mail");
    let make = |owner: &str, owed: &[&str]| {
        let mut argv = vec!["create-duty", "--owner", owner, "--deadline", "0", "--text", "do it", "--item", "it", "--when", "release-active=none"];
        argv.extend(owed);
        let made = store.ok(&argv);
        serde_json::from_str::<serde_json::Value>(&made).unwrap()["duty_id"].as_str().unwrap().to_string()
    };
    let concierges = make("concierge", &[]);
    let owed = make("o", &["--owed-to", "operator"]);
    let unreported = make("o", &[]);
    let (mut rig, stream, tick) = served(&store, "releases-here");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");

    let listed = serde_json::from_str::<serde_json::Value>(&store.ok(&["list-duties"])).unwrap();
    let published: Vec<serde_json::Value> = rig
        .requested()
        .iter()
        .filter(|r| r.name == decider::PUBLISH)
        .map(|r| serde_json::from_str(&r.input).unwrap())
        .collect();
    for (id, owner) in [(&concierges, "concierge"), (&owed, "o"), (&unreported, "o")] {
        let row = listed["duties"].as_array().unwrap().iter().find(|d| d["duty_id"] == id.as_str()).unwrap();
        assert_eq!(row["overdue"], true, "{row}");
        let prefix = format!("duty/{owner}");
        assert!(
            published.iter().any(|c| c["prefix"] == prefix.as_str() && c["set"][id.as_str()]["state"] == "OVERDUE"),
            "{id}: {published:?}"
        );
    }
    let mailed: Vec<String> = rig
        .requested()
        .iter()
        .filter(|r| r.name == duties::MAIL)
        .map(|r| serde_json::from_str::<duties::Duty>(&r.input).unwrap().duty_id)
        .collect();
    assert_eq!(mailed, [unreported]);
}

#[test_id(tv707ml)]
#[test]
fn a_duty_on_an_ask_answered_before_it_was_added_is_marked_due_over_a_served_store() {
    let store = LcStore::serving("duties-ask");
    store.ok(&["create-ask", "sp-q"]);
    store.ok(&["close-ask", "sp-q", "--exit", "answered", "--quote", "yes", "--channel", "pane", "--actor", "t"]);
    let made = store.ok(&[
        "create-duty", "--owner", "o", "--deadline", FAR, "--text", "follow through", "--when", "ask-answered=sp-q",
    ]);
    let id = serde_json::from_str::<serde_json::Value>(&made).unwrap()["duty_id"].as_str().unwrap().to_string();
    let (mut rig, stream, tick) = served(&store, "releases-here");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the first turn learns which ask to read");
    rig.advance(0).expect("the second turn judges it");
    let shown = store.ok(&["show-duty", &id]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&shown).unwrap()["state"], "DUE", "{:?}", names(&rig));
}

#[test_id(ti5w5am)]
#[test]
fn the_duty_an_answer_opens_on_a_served_store_is_due_the_configured_seconds_after_it() {
    let store = LcStore::serving_with("duties-follow-through", &[("SPIRA_ASK_FOLLOWTHROUGH_SECS", "777")]);
    store.ok(&["create-ask", "sp-q"]);
    store.ok(&["close-ask", "sp-q", "--exit", "answered", "--quote", "yes", "--channel", "pane", "--actor", "t"]);
    // close-ask answers 0 with the duty still owed when its deadline passes between its two writes.
    store.ok(&["open-ask-duty", "sp-q"]);
    let json = |argv: &[&str]| serde_json::from_str::<serde_json::Value>(&store.ok(argv)).unwrap();
    let asks = json(&["list-asks", "--bare", "--ids", "sp-q"]);
    let closed: u64 = asks[0]["closed_at"].as_str().unwrap().parse().unwrap();
    let duties = json(&["list-duties", "--owner", "concierge"]);
    assert_eq!(duties["duties"][0]["deadline"].as_u64(), Some(closed + 777), "{duties}");
    assert_eq!(duties["duties"].as_array().unwrap().len(), 1);
}

#[test_id(t2s00tw)]
#[test]
fn the_registered_row_is_woken_by_every_store_key_the_decider_reads_a_move_from() {
    let (declared, _) = registered::<duties::Decide>(DECLARATION, ROW, &[("SPIRA_RELEASES", "releases-here"), ("SPIRA_HOME_REPO_SHIPS_RELEASE", "true")]);
    assert_eq!(declared.wakes, duties::READS);
    assert_eq!(declared.reads, [duties::READS, duties::LOOKS].concat());
}

struct Pinned(std::collections::BTreeMap<String, String>);

impl task_kernel::Settings for Pinned {
    fn task_config(&self) -> &std::collections::BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn queue_dir(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn repo_map(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn wiki(&self) -> &std::path::Path {
        std::path::Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(t1h5x7b)]
#[test]
fn the_current_link_under_the_releases_directory_is_the_file_it_wakes_on_and_a_duty_waiting_on_a_release_asks_the_disk() {
    let releases = testkit::TempDir::new("duties-releases");
    let dir = releases.path().to_string_lossy().to_string();
    let pinned = Pinned([("SPIRA_RELEASES".to_string(), dir.clone())].into());
    let files = task_kernel::decide::watched::<duties::Decide, _>(&pinned);
    assert_eq!(files, [releases.path().join("current")]);
    let store = LcStore::serving("duties-release");
    duty(&store, FAR, "release-active=r1");
    let (mut rig, stream, tick) = served(&store, &dir);
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    let asks: Vec<_> = rig
        .requested()
        .iter()
        .filter(|r| r.name == duties::RELEASE)
        .map(|r| serde_json::from_str::<duties::ReleaseAsk>(&r.input).unwrap())
        .collect();
    assert_eq!(asks.len(), 1, "{:?}", names(&rig));
    assert_eq!(asks[0].releases, dir);
}

fn published(rig: &TaskRig) -> usize {
    rig.requested().iter().filter(|r| r.name == decider::PUBLISH).count()
}

#[test_id(tmocwa1)]
#[test]
fn a_topic_the_journal_holds_as_published_is_not_published_again_on_the_first_turn() {
    let store = LcStore::serving("duties-resume");
    let id = duty(&store, FAR, "fleet-idle");
    store.ok(&["mark-duty", &id, "--as", "due"]);

    let (mut fresh, stream, tick) = served(&store, "releases-here");
    fresh.tick(&stream, tick).expect("the wake runs");
    fresh.advance(0).expect("the turn runs");
    assert_eq!(published(&fresh), 1, "{:?}", names(&fresh));

    let (mut rig, stream, tick) = served(&store, "releases-here");
    let (declared, reg) = registered::<duties::Decide>(DECLARATION, ROW, &[("SPIRA_RELEASES", "releases-here"), ("SPIRA_HOME_REPO_SHIPS_RELEASE", "true")]);
    let held = serde_json::json!({
        "key": id,
        "value": {
            "owner": "o",
            "version": 0,
            "topic": {"state": "DUE", "item": "it", "deadline": FAR.parse::<u64>().unwrap(), "text": "do it"},
        },
    });
    rig.journal
        .commit(&Turn {
            state: vec![StateRow {
                task: declared.name.clone(),
                skey: runtime::rows::entry_key("held", &id),
                value: held.to_string(),
                at: 0,
            }],
            tasks: [declared.name.clone()].into(),
            ..Turn::default()
        })
        .expect("the carry is stored");
    rig.reopen(reg).expect("the runtime restarts");
    rig.tick(&stream, tick).expect("the wake runs");
    rig.advance(0).expect("the turn runs");
    assert_eq!(published(&rig), 0, "{:?}", names(&rig));
}
