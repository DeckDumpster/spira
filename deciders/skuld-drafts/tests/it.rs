//! `skuld-drafts` through the scheduler's own call path: the decider composed from its declaration,
//! the engine fetching what moved and the states from a served `spira-lc` store under the task's
//! name, a request's content answered by a double (the served fixture holds no content store),
//! and the conditions it holds published as `watch.publish`.

use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts};
use deciders::skuld_drafts as sd;
use drafts::{draft_key, DraftMark};
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
const STATE: &str = "skuld-drafts.state";
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_SKULD_LABEL", "skuld"),
    ("SPIRA_STEWARD_DEADLINE_SECS", "600"),
    ("SPIRA_SOURCE_CHECK_CATCHUP_MAX", "2"),
    ("SPIRA_SOURCE_CHECK_DEADLINE_SECS", "900"),
];

/// The store's facts, remembering the revision each read of what moved started from.
struct Recording {
    store: StoreFacts,
    since: Arc<Mutex<Vec<String>>>,
}

impl FactSource for Recording {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        for ask in asks {
            if let Ask::Read { argv, .. } = ask {
                if let Some(Arg::Text(from)) = argv
                    .iter()
                    .skip_while(|a| **a != Arg::text("--since"))
                    .nth(1)
                {
                    self.since.lock().unwrap().push(from.clone());
                }
            }
        }
        self.store.fetch(task, asks)
    }
}

fn registration_of() -> runtime::event::Registration {
    registration::<sd::Decide>(DECLARATION, CONFIG).1
}

/// What `content show` prints for a request with one draft, filed or not.
fn request(filed: bool) -> String {
    let notes = "### Draft: A\n\nthe text\n\n";
    let mut metadata = if filed {
        serde_json::json!({ draft_key(DraftMark::Filed, "A"): "sp-new" })
    } else {
        serde_json::json!({})
    };
    metadata["note_writers"] = format!("0:{}:session;", notes.len()).into();
    serde_json::json!([{"title": "Plan the work", "priority": 2, "labels": ["skuld"],
        "notes": notes, "metadata": metadata}])
    .to_string()
}

struct World {
    rig: TaskRig,
    stream: &'static str,
    tick: EventKind,
    since: Arc<Mutex<Vec<String>>>,
}

/// The row over `store`, a request's content being `shown`.
fn world(store: &LcStore, shown: String) -> World {
    let (_, stream, tick) = task_kernel::decide::boot(sd::NAME);
    let socket = store.socket().to_path_buf();
    let since = Arc::new(Mutex::new(vec![]));
    let rig = TaskRig::new(1, registration_of())
        .expect("the row boots")
        .with_facts(Arc::new(Recording {
            store: StoreFacts {
                lc_socket: socket.clone(),
                bound: FETCH_BOUND,
            },
            since: since.clone(),
        }))
        .double(STORE_CALL, move |input| {
            let argv = decider::store_argv(input).expect("a store call names its argv");
            match argv.first().map(String::as_str) {
                Some("content") => Ok(shown.clone()),
                Some("work") => Ok("sp-pass\n".into()),
                _ => runtime::ports::task_scope::as_task(sd::NAME, || {
                    store_call(&socket, FETCH_BOUND, input)
                }),
            }
        })
        .double("watch.publish", |_| Ok(String::new()));
    World {
        rig,
        stream,
        tick,
        since,
    }
}

impl World {
    /// The carry a predecessor journaled, as main stores it: a row for `through` and one for
    /// `watch`, handed to a runtime that restarts.
    fn resumed_from(&mut self, through: u64, watch: &str) {
        let row = |skey: &str, value: String| StateRow {
            task: sd::NAME.into(),
            skey: skey.into(),
            value,
            at: 0,
        };
        self.rig
            .journal
            .commit(&Turn {
                state: vec![row("through", through.to_string()), row("watch", watch.into())],
                tasks: [sd::NAME.to_string()].into(),
                ..Turn::default()
            })
            .expect("the carry is stored");
        self.rig
            .reopen(registration_of())
            .expect("the runtime restarts");
    }

    fn woken(&mut self) {
        self.rig
            .tick(self.stream, self.tick.clone())
            .expect("the turn reads the store");
        self.rig.advance(0).expect("the turns that follow run");
    }

    fn published(&self) -> Vec<serde_json::Value> {
        self.rig
            .requested()
            .iter()
            .filter(|q| q.name == "watch.publish")
            .map(|q| serde_json::from_str(&q.input).expect("a publish is json"))
            .collect()
    }

    fn shown(&self) -> Vec<Vec<String>> {
        self.rig
            .requested()
            .iter()
            .filter(|q| q.name == STORE_CALL)
            .filter_map(|q| decider::store_argv(&q.input))
            .filter(|argv| argv[0] == "content")
            .collect()
    }

    fn states(&self) -> usize {
        self.rig
            .journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .count()
    }

    /// The watch row the task last journaled.
    fn watch(&self) -> String {
        self.rig
            .journal
            .state_row(&(sd::NAME.to_string(), "watch".to_string()))
            .expect("the held conditions are journaled")
            .value
    }
}

fn without_source_check(tag: &str) -> LcStore {
    LcStore::serving_with(tag, &[("SPIRA_RUNES", r#"["builder","skuld"]"#)])
}

fn head(store: &LcStore) -> u64 {
    let seen: serde_json::Value =
        serde_json::from_str(&store.ok(&["event-seq", "--head"])).expect("event-seq is json");
    seen["seq"].as_u64().expect("event-seq names a seq")
}

fn done(store: &LcStore, id: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Done":{"delivers":"the drafts"}}"#,
    ]);
}

#[test_id(tlkt6km)]
#[test]
fn a_done_request_with_an_unfiled_draft_is_held_on_its_topic_and_the_reads_are_the_tasks() {
    let store = without_source_check("skuld-drafts-held");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    let mut w = world(&store, request(false));
    w.resumed_from(carried, "{}");
    w.woken();
    assert_eq!(w.shown(), [["content", "show", "sp-r", "--json"].map(String::from)]);
    let published = w.published();
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0]["prefix"], "watch/skuld-drafts");
    assert!(
        published[0]["set"]["sp-r"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Plan the work") && t.contains("1 unfiled")),
        "{published:?}"
    );
    let (declared, _) = registration::<sd::Decide>(DECLARATION, CONFIG);
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(read.iter().any(|p| p == "lifecycle/"), "{read:?}");
    assert!(undeclared.is_empty(), "reads the declaration does not name: {undeclared:?}");
}

#[test_id(t7of61n)]
#[test]
fn a_request_whose_notes_predate_writer_records_has_its_drafts_listed_for_source_check() {
    let store = LcStore::serving_with(
        "skuld-drafts-predating",
        &[("SPIRA_RUNES", r#"["builder","skuld","source-check"]"#)],
    );
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    let mut book = drafts::notes::Notebook {
        notes: "### Draft: A\n\nthe text".into(),
        ..Default::default()
    };
    book.write("dwarf", "Released by dwarf: waits on its answer.");
    let shown = serde_json::json!([{"title": "Plan the work", "priority": 2,
        "labels": ["skuld", "repo:spira"], "notes": book.notes, "metadata": book.metadata}])
    .to_string();
    let mut w = world(&store, shown);
    w.resumed_from(carried, "{}");
    w.woken();
    let filed: Vec<String> = w
        .rig
        .requested()
        .iter()
        .filter_map(|q| decider::store_argv(&q.input))
        .filter(|argv| argv[0] == "work")
        .map(|argv| argv.join(" "))
        .collect();
    assert!(
        filed.iter().any(|a| a.contains("--for source-check")),
        "{filed:?} {:?}",
        w.published()
    );
}

#[test_id(tghrxae)]
#[test]
fn a_turn_that_moves_only_the_revision_journals_nothing_and_the_next_reads_from_it_and_a_changed_condition_journals(
) {
    let store = without_source_check("skuld-drafts-journal");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    store.ok(&["create-bead", "sp-q", "--repo", "spira", "--ready"]);
    let moved = head(&store);
    let mut w = world(&store, request(false));
    w.resumed_from(carried, "{}");
    w.woken();
    assert_eq!(w.states(), 0, "the look that only moved the revision journaled nothing");
    assert!(w.shown().is_empty() && w.published().is_empty());
    w.rig.boot_again().expect("the next turn runs");
    assert_eq!(
        w.since.lock().unwrap().last().map(String::as_str),
        Some(moved.to_string().as_str()),
        "the next look starts at the revision the quiet one moved to"
    );
    done(&store, "sp-r");
    w.rig.boot_again().expect("the next turn runs");
    w.rig.advance(0).expect("the look ends");
    assert_eq!(w.published().len(), 1);
    assert_eq!(w.states(), 1, "a look that changed what is held journaled it");
}

#[test_id(t4kj1v6)]
#[test]
fn a_carry_main_journaled_with_a_held_request_is_resumed_neither_dropping_nor_repeating_its_condition(
) {
    let store = without_source_check("skuld-drafts-resume");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    let mut first = world(&store, request(false));
    first.resumed_from(carried, "{}");
    first.woken();
    assert_eq!(first.published().len(), 1);
    let held = first.watch();
    let through = head(&store);
    let mut again = world(&store, request(false));
    again.resumed_from(through, &held);
    again.woken();
    assert!(again.published().is_empty(), "the held condition is not said again");
    assert_eq!(again.shown().len(), 1, "the held request is read though nothing moved for it");
    let mut filed = world(&store, request(true));
    filed.resumed_from(through, &held);
    filed.woken();
    let cleared = filed.published();
    assert_eq!(cleared.len(), 1, "{cleared:?}");
    assert_eq!(cleared[0]["clear"], serde_json::json!(["sp-r"]));
}

#[test_id(tpd48sa)]
#[test]
fn a_carry_with_no_revision_takes_the_head_as_its_baseline_and_holds_nothing_raised_before_it() {
    let store = without_source_check("skuld-drafts-baseline");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    done(&store, "sp-r");
    let mut w = world(&store, request(false));
    w.woken();
    assert!(w.shown().is_empty() && w.published().is_empty());
    let carry: sd::Carry = serde_json::from_str(
        &w.rig
            .journaled()
            .into_iter()
            .rfind(|e| e.kind.tag == STATE)
            .expect("the baseline is journaled")
            .kind
            .body,
    )
    .expect("the carry parses");
    assert_eq!(carry.through, Some(head(&store)));
}
