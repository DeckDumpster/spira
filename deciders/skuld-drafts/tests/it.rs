//! `skuld-drafts` through the scheduler's own call path: the decider composed from its declaration,
//! the engine fetching what moved and the states from a served `spira-lc` store under the task's
//! name, a request's content answered by a double (the served fixture holds no content store),
//! and the conditions it holds published as `watch.publish`.
//!
//! The filing tests instead serve a real content store (`testkit::filing_store`), so the decider's
//! `work skuld-*` calls reach `bead.sh` as they do in service.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts};
use deciders::skuld_drafts as sd;
use drafts::{draft_key, DraftMark};
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::filing_store::FilingStore;
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
const STATE: &str = "skuld-drafts.state";
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_SKULD_LABEL", "skuld"),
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
    world_answering(store, shown, Ok("sp-pass\n"))
}

/// [`world`], a `work` call answered `filed`.
fn world_answering(store: &LcStore, shown: String, filed: Result<&'static str, &'static str>) -> World {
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
                Some("work") => filed.map(str::to_string).map_err(str::to_string),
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
        self.resumed_with(&[
            ("through", through.to_string()),
            ("watch", watch.into()),
            ("cutoff", "0".into()),
        ]);
    }

    fn resumed_with(&mut self, rows: &[(&str, String)]) {
        let row = |skey: &str, value: String| StateRow {
            task: sd::NAME.into(),
            skey: skey.into(),
            value,
            at: 0,
        };
        self.rig
            .journal
            .commit(&Turn {
                state: rows.iter().map(|(k, v)| row(k, v.clone())).collect(),
                tasks: [sd::NAME.to_string()].into(),
                ..Turn::default()
            })
            .expect("the carry is stored");
        self.restarted();
    }

    fn restarted(&mut self) {
        self.rig
            .reopen(registration_of())
            .expect("the runtime restarts");
    }

    fn cutoff(&self) -> String {
        self.rig
            .journal
            .state_row(&(sd::NAME.to_string(), "cutoff".to_string()))
            .expect("the cutoff is journaled")
            .value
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

const FILING_ROSTER: &str = r#"["builder","skuld","source-check"]"#;
const FILING_KEYS: [(&str, &str); 2] = [("SPIRA_RUNES", FILING_ROSTER), ("SPIRA_SKULD_LABEL", "skuld")];

/// The served content store, and what a filing test reads and writes in it.
struct Filer(FilingStore);

impl std::ops::Deref for Filer {
    type Target = FilingStore;
    fn deref(&self) -> &FilingStore {
        &self.0
    }
}

impl Filer {
    fn new(tag: &str) -> Filer {
        Filer(FilingStore::serving(tag, &FILING_KEYS))
    }

    /// `demo` fails its landing contract, and nothing overrides that.
    fn enforcing_contract(tag: &str) -> Filer {
        let store = FilingStore::serving_enforcing_contract(tag, &FILING_KEYS);
        testkit::write_exe(
            store.dir().join("release/bin/repo-contract"),
            "#!/bin/sh\necho 'not met submit-checks: none declared'\nexit 1\n",
        );
        Filer(store)
    }

    fn create(&self, title: &str, labels: &str, priority: &str) -> String {
        self.create_with(title, labels, priority, "## Build\nthe old thing")
    }

    fn create_with(&self, title: &str, labels: &str, priority: &str, brief: &str) -> String {
        let out = self.ok(&[
            "content", "create", title, "--silent", "-l", labels, "-p", priority, "-d",
            brief,
        ]);
        out.lines().last().expect("an id").trim().to_string()
    }

    fn row(&self, id: &str) -> serde_json::Value {
        let out = self.ok(&["show", id]);
        serde_json::Deserializer::from_str(&out)
            .into_iter::<serde_json::Value>()
            .next()
            .unwrap()
            .unwrap()["bead"]
            .clone()
    }

    fn express(&self, id: &str) -> bool {
        matches!(
            self.row(id)["express"].as_str(),
            Some("1" | "true")
        )
    }

    fn event(&self, id: &str, kind: &str) {
        let row = self.row(id);
        self.ok(&[
            "event",
            "bead",
            id,
            "--expect",
            row["state"].as_str().expect("a state"),
            "--version",
            row["version"].as_str().unwrap_or(&row["version"].to_string()),
            "--actor",
            "t",
            "--kind",
            kind,
        ]);
    }

    fn issue(&self, id: &str) -> serde_json::Value {
        let out = self.ok(&["content", "show", id, "--json"]);
        serde_json::from_str::<serde_json::Value>(&out).unwrap()[0].clone()
    }

    /// A DONE Skuld request whose `notes` its session wrote, the source check matching them.
    /// The revision the decider has read to is taken before it ends.
    fn request(&self, notes: &[&str], express: bool) -> (String, u64) {
        let id = self.create("Plan the work", "repo:demo,skuld", "1");
        let carried = self.done_after(&id, notes, express, drafts::source_check::Call::Match, serde_json::json!({}));
        (id, carried)
    }

    /// A DONE Skuld request with the brief `BRIEF`, which the source check found `gaps` 2 on.
    fn gapped(&self, notes: &[&str], express: bool) -> (String, u64) {
        let id = self.create_with("Plan the work", "repo:demo,skuld", "1", BRIEF);
        let carried = self.done_after(&id, notes, express, drafts::source_check::Call::Gaps(2), ledger());
        (id, carried)
    }

    fn done_after(
        &self,
        id: &str,
        notes: &[&str],
        express: bool,
        call: drafts::source_check::Call,
        ledger: serde_json::Value,
    ) -> u64 {
        self.ok(&["create-bead", id, "--repo", "demo", "--ready"]);
        for note in notes {
            self.ok(&["work", id, "note", note, "--writer", "session"]);
        }
        if express {
            self.ok(&["express", id]);
        }
        self.record_verdict(id, call, ledger);
        let carried = head_of(&self.ok(&["event-seq", "--head"]));
        self.event(id, r#"{"Done":{"delivers":"the drafts"}}"#);
        carried
    }

    /// The Skuld requests other than `request`.
    fn redrafts_of(&self, request: &str) -> Vec<String> {
        let out = self.ok(&[
            "content", "list", "--label", "skuld", "--all", "--limit", "0", "--json",
        ]);
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
        rows.iter()
            .filter_map(|r| r["id"].as_str())
            .filter(|id| *id != request)
            .map(str::to_string)
            .collect()
    }

    fn declined(&self, request: &str, title: &str) -> String {
        let key = draft_key(DraftMark::Declined, title);
        self.issue(request)["metadata"][&key].as_str().unwrap_or("").to_string()
    }

    fn judge(&self, request: &str) {
        self.record_verdict(request, drafts::source_check::Call::Match, serde_json::json!({}));
    }

    fn record_verdict(&self, request: &str, call: drafts::source_check::Call, ledger: serde_json::Value) {
        let shown = self.issue(request);
        let metadata = shown["metadata"].as_object().cloned().unwrap_or_default();
        let session = drafts::Session::read(shown["notes"].as_str().unwrap(), &metadata)
            .expect("the notes read");
        let record = drafts::source_check::Record {
            call,
            judged: drafts::source_check::judgeable(&session, &metadata),
            ledger,
        };
        let pair = format!("{}={}", record.key(), record.encode());
        self.ok(&["content", "update", request, "--set-metadata", &pair]);
    }

    /// The items filed from a request, by title.
    fn items(&self) -> Vec<serde_json::Value> {
        let out = self.ok(&[
            "content", "list", "--label", "plan", "--all", "--limit", "0", "--json",
        ]);
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list")
    }

    fn filed_as(&self, request: &str, title: &str) -> String {
        let key = draft_key(DraftMark::Filed, title);
        self.issue(request)["metadata"][&key]
            .as_str()
            .unwrap_or_else(|| panic!("{title} is not recorded as filed"))
            .to_string()
    }
}

impl Filer {
    /// Every draft of `request` declined against a redraft is named by it, and so is every draft
    /// declined against any of its other redrafts.
    fn assert_declined_drafts_are_named(&self, request: &str, titles: &[&str]) {
        let redrafts = self.redrafts_of(request);
        for title in titles {
            let why = self.declined(request, title);
            let against: Vec<&String> = redrafts.iter().filter(|r| why.contains(r.as_str())).collect();
            assert_eq!(against.len(), 1, "{title}: {why}");
            let body = self.issue(against[0])["description"].as_str().expect("a body").to_string();
            assert!(drafts::source_check::drafts_named(&body).iter().any(|n| n == title), "{title}: {why}\n{body}");
        }
    }

    /// The steward's return of `title`: its own redraft request, then the draft declined.
    fn returned(&self, request: &str, title: &str) -> String {
        self.concierge(&[
            "file", &format!("Redraft: {title}"), "--for", "skuld", "--repo", "demo", "--priority", "1",
            "--redraft-of", request, "--no-issue",
        ]);
        let filed = self.redrafts_of(request).pop().expect("a redraft");
        let mark = format!("{}=returned by the steward; redraft requested in {filed}", draft_key(DraftMark::Declined, title));
        self.ok(&["content", "update", request, "--set-metadata", &mark]);
        filed
    }
}

const BRIEF: &str = "## Build\nThe lantern must be trimmed before dusk.";

/// Failing rows too long to all fit on a line.
fn ledger() -> serde_json::Value {
    let quote = |n: usize| format!("requirement number {n} {}", "that the draft drops ".repeat(8));
    serde_json::json!({
        "requirements": (1..=6).map(|n| serde_json::json!({"quote": quote(n), "mark": "missing"})).collect::<Vec<_>>(),
        "findings": ["the last thing wrong"],
    })
}

fn head_of(printed: &str) -> u64 {
    let seen: serde_json::Value = serde_json::from_str(printed).expect("event-seq is json");
    seen["seq"].as_u64().expect("event-seq names a seq")
}

/// The row over the filing world. While `lose` is set, a filing is made and its answer lost; while
/// `down` is set, none is made.
struct Filing {
    w: World,
    called: Arc<Mutex<Vec<Vec<String>>>>,
    lose: Arc<AtomicBool>,
    down: Arc<AtomicBool>,
}

fn filing_world(filer: &Filer, carried: u64) -> Filing {
    let mut f = unstarted_filing_world(filer);
    f.w.resumed_from(carried, "{}");
    f
}

fn unstarted_filing_world(filer: &Filer) -> Filing {
    let (_, stream, tick) = task_kernel::decide::boot(sd::NAME);
    let socket = filer.socket().to_path_buf();
    let called = Arc::new(Mutex::new(vec![]));
    let lose = Arc::new(AtomicBool::new(false));
    let down = Arc::new(AtomicBool::new(false));
    let (calls, lost, unreachable) = (called.clone(), lose.clone(), down.clone());
    let rig = TaskRig::new(1, registration_of())
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        }))
        .double(STORE_CALL, move |input| {
            let argv = decider::store_argv(input).expect("a store call names its argv");
            let filing = argv.first().is_some_and(|a| a == "work");
            if filing {
                calls.lock().unwrap().push(argv);
                if unreachable.load(Ordering::SeqCst) {
                    return Err("the store is unreachable".into());
                }
            }
            let answer = runtime::ports::task_scope::as_task(sd::NAME, || {
                store_call(&socket, FETCH_BOUND, input)
            });
            match filing && lost.load(Ordering::SeqCst) {
                true => Err("the answer was lost".into()),
                false => answer,
            }
        })
        .double("watch.publish", |_| Ok(String::new()));
    let w = World {
        rig,
        stream,
        tick,
        since: Arc::default(),
    };
    Filing { w, called, lose, down }
}

impl Filing {
    fn again(&mut self) {
        self.w.rig.boot_again().expect("the next turn runs");
        self.w.rig.advance(0).expect("the look ends");
    }

    fn filings(&self) -> usize {
        self.called.lock().unwrap().len()
    }

    /// The lines published once, to `watch/skuld-drafts/event`.
    fn said(&self) -> Vec<String> {
        self.w
            .published()
            .iter()
            .filter_map(|p| p["event"]["text"].as_str().map(str::to_string))
            .collect()
    }

    /// The line held for `request`, as last published; `None` once cleared or never held.
    fn line(&self, request: &str) -> Option<String> {
        self.w.published().iter().fold(None, |held, p| {
            if p["clear"].as_array().is_some_and(|c| c.iter().any(|i| i == request)) {
                None
            } else {
                p["set"][request]["text"]
                    .as_str()
                    .map(str::to_string)
                    .or(held)
            }
        })
    }
}

const ONE: &str = "### Draft: One\n\n## Build\nthe first thing\nDepends: none";
const BY_HAND: &str = "### Draft: By hand\n\n## Build\nthe third thing\nDepends: none";
const THREE: &str = "### Draft: Three\n\n## Build\nthe third part\nDepends: none";
const TWO: &str = "### Draft: Two\n\n## Build\nthe second thing\nDepends: draft 1";

fn blocks(issue: &serde_json::Value) -> Vec<String> {
    issue["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["type"] == "blocks")
        .filter_map(|d| d["depends_on_id"].as_str().map(str::to_string))
        .collect()
}

#[test_id(tjw132d)]
#[test]
fn a_done_request_in_a_briefed_repository_is_filed_although_a_steward_pass_was_recorded_on_it() {
    let filer = Filer::new("skuld-drafts-no-steward-hold");
    filer.write_brief("## Conventions\n- use the helper\n");
    let id = filer.create("Plan the work", "repo:demo,skuld", "1");
    filer.ok(&["content", "update", &id, "--set-metadata", "steward_pass=sp-pass@1@drafts"]);
    let carried = filer.done_after(&id, &[ONE], false, drafts::source_check::Call::Match, serde_json::json!({}));
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.issue(&filer.filed_as(&id, "One"))["metadata"]["drafted_by"], id.as_str());
    let said = f.said();
    assert!(said.len() == 1 && !said[0].contains("steward"), "{said:?}");
    assert_eq!(f.line(&id), None);
}

#[test_id(tpkr5sa)]
#[test]
fn a_matched_requests_drafts_are_filed_in_order_with_their_edges_and_said_in_one_line() {
    let filer = Filer::new("skuld-drafts-filed");
    let (request, carried) = filer.request(&[ONE, TWO], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let (one, two) = (filer.filed_as(&request, "One"), filer.filed_as(&request, "Two"));
    for id in [&one, &two] {
        let issue = filer.issue(id);
        assert_eq!(issue["priority"], 1, "{issue}");
        assert_eq!(issue["metadata"]["drafted_by"], request.as_str(), "{issue}");
        let labels = issue["labels"].to_string();
        assert!(labels.contains("plan") && labels.contains("repo:demo"), "{labels}");
        assert!(!filer.express(id));
    }
    assert_eq!(blocks(&filer.issue(&two)), std::slice::from_ref(&one));
    assert!(blocks(&filer.issue(&one)).is_empty());
    assert_eq!(filer.items().len(), 2);
    let said = f.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains(&request)
            && said[0].contains(&format!("{one} \"One\""))
            && said[0].contains(&format!("{two} \"Two\"")),
        "{said:?}"
    );
    assert_eq!(f.line(&request), None);
}

#[test_id(t2uqpap)]
#[test]
fn a_contract_fix_requests_draft_is_filed_as_one_and_no_other_is_admitted() {
    for (tag, labels, fixes) in [
        ("skuld-drafts-item-fix", "repo:demo,repo-contract-fix,skuld", true),
        ("skuld-drafts-item-nofix", "repo:demo,skuld", false),
    ] {
        let filer = Filer::enforcing_contract(tag);
        let id = filer.create("Plan the work", labels, "1");
        let carried = filer.done_after(&id, &[ONE], false, drafts::source_check::Call::Match, serde_json::json!({}));
        let mut f = filing_world(&filer, carried);
        f.w.woken();
        assert_eq!(f.filings(), 1);
        if fixes {
            let item = filer.filed_as(&id, "One");
            let labels = filer.issue(&item)["labels"].to_string();
            assert!(labels.contains("repo-contract-fix"), "{labels}");
        } else {
            f.w.rig.advance(sd::CADENCE_MS).expect("the look that says so");
            let line = f.line(&id).expect("held");
            assert!(line.contains("demo does not meet the landing contract"), "{line}");
            assert!(filer.items().is_empty());
        }
    }
}

#[test_id(t3qv2q5)]
#[test]
fn the_narrow_listing_is_served_from_the_content_store_of_every_labelled_request() {
    let filer = Filer::new("skuld-drafts-narrow");
    let (done, _) = filer.request(&[ONE], false);
    let open = filer.create("Plan again", "repo:demo,skuld", "1");
    let out = filer.ok(&[
        "content", "list", "--label", "skuld", "--all", "--limit", "0", "--descriptions", "--json",
    ]);
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list");
    let ids: std::collections::BTreeSet<&str> = rows.iter().filter_map(|r| r["id"].as_str()).collect();
    assert_eq!(ids, [done.as_str(), open.as_str()].into());
    for r in &rows {
        let keys: std::collections::BTreeSet<&str> = r.as_object().expect("a row").keys().map(String::as_str).collect();
        assert_eq!(keys, ["created_at", "description", "id"].into(), "{r}");
        assert!(r["description"].as_str().unwrap().contains("the old thing"), "{r}");
    }
}

#[test_id(tvpn9jr)]
#[test]
fn an_express_requests_items_are_filed_express() {
    let filer = Filer::new("skuld-drafts-express");
    let (request, carried) = filer.request(&[ONE, TWO], true);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    for title in ["One", "Two"] {
        let id = filer.filed_as(&request, title);
        assert!(filer.express(&id), "{title}");
    }
}

#[test_id(tpowj97)]
#[test]
fn a_replacement_is_applied_while_its_item_waits_and_named_while_a_builder_holds_it() {
    let filer = Filer::new("skuld-drafts-replace");
    let item = |title: &str| {
        let id = filer.create(title, "repo:demo,plan,spira", "2");
        filer.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
        id
    };
    let (ready, held) = (item("Ready one"), item("Held one"));
    filer.event(
        &held,
        r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#,
    );
    let notes = [
        format!("### Replace {ready}: Ready one\n\n## Build\nthe new ready body"),
        format!("### Replace {held}: Held one\n\n## Build\nthe new held body"),
    ];
    let (request, carried) = filer.request(&[&notes[0], &notes[1]], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let body = |id: &str| filer.issue(id)["description"].as_str().unwrap_or("").to_string();
    assert!(body(&ready).contains("the new ready body"), "{}", body(&ready));
    assert!(!body(&held).contains("the new held body"));
    let said = f.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(&ready) && !said[0].contains(&held), "{said:?}");
    let line = f.line(&request).expect("the held replacement keeps the request held");
    assert!(line.contains(&held) && line.contains("waits"), "{line}");
    filer.event(&held, r#""Release""#);
    f.again();
    assert!(body(&held).contains("the new held body"), "{}", body(&held));
    assert_eq!(f.said().len(), 2, "{:?}", f.said());
    assert_eq!(f.line(&request), None);
}

/// A follow-up held by `request`'s review of "Gone", which was then declined.
fn declined_follow_up(filer: &Filer, request: &str) -> String {
    let id = filer.create("Follow up", "repo:demo,plan,spira", "2");
    filer.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    let why = drafts::source_check::hold_why(request);
    filer.ok(&["hold", &id, "manual", &why, "t", "--purpose", "sequence"]);
    for (mark, value) in [(DraftMark::Held, id.as_str()), (DraftMark::Declined, "dup")] {
        let pair = format!("{}={value}", draft_key(mark, "Gone"));
        filer.ok(&["content", "update", request, "--set-metadata", &pair]);
    }
    id
}

fn assert_released_as_declined(filer: &Filer, follow_up: &str) {
    let row = filer.row(follow_up);
    assert!(!row["holds"].to_string().contains("manual"), "{row}");
    let issue = filer.issue(follow_up);
    let notes = issue["notes"].as_str().unwrap_or("");
    assert_eq!(notes.matches("was declined: it stands as filed").count(), 1, "{notes}");
}

/// The verbs, over a title already filed or applied with a declined review's hold still standing.
#[test_id(tlgxd32)]
#[test]
fn a_repeat_of_spiras_filing_or_replacement_releases_what_still_stands() {
    let filer = Filer::new("skuld-drafts-release-repeat");
    let (request, _) = filer.request(&[GONE, ONE], false);
    let item = filer.create("One", "plan,repo:demo", "1");
    filer.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    let mark = format!("{}={item}", draft_key(DraftMark::Filed, "One"));
    filer.ok(&["content", "update", &request, "--set-metadata", &mark]);
    for verb in [vec!["skuld-file", &request, "One"], vec!["skuld-amend", &request, &item, "One"]] {
        let follow_up = declined_follow_up(&filer, &request);
        let mut argv = vec!["work", "-"];
        argv.extend(verb);
        argv.extend(["--actor", drafts::FILER]);
        filer.ok(&argv);
        assert_released_as_declined(&filer, &follow_up);
    }
}

const GONE: &str = "### Draft: Gone\n\n## Build\nthe dropped thing\nDepends: none";

#[test_id(twirz9u)]
#[test]
fn spiras_filing_of_the_last_draft_releases_the_follow_up_whose_review_was_declined() {
    let filer = Filer::new("skuld-drafts-release-file");
    let (request, carried) = filer.request(&[GONE, ONE], false);
    let follow_up = declined_follow_up(&filer, &request);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    filer.filed_as(&request, "One");
    assert_released_as_declined(&filer, &follow_up);
}

#[test_id(tg0p4t1)]
#[test]
fn spiras_last_replacement_releases_the_follow_up_whose_review_was_declined() {
    let filer = Filer::new("skuld-drafts-release-replace");
    let ready = filer.create("Ready one", "repo:demo,plan,spira", "2");
    filer.ok(&["create-bead", &ready, "--repo", "demo", "--ready"]);
    let replace = format!("### Replace {ready}: Ready one\n\n## Build\nthe new ready body");
    let (request, carried) = filer.request(&[GONE, &replace], false);
    let follow_up = declined_follow_up(&filer, &request);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.filed_as(&request, "Ready one"), ready);
    assert_released_as_declined(&filer, &follow_up);
}

#[test_id(tj1oufm)]
#[test]
fn a_refused_draft_is_named_holds_back_what_waits_on_it_and_is_not_tried_again() {
    let filer = Filer::new("skuld-drafts-refused");
    let bad = "### Draft: One\n\n## Build\nthe first thing\nDepends: sp-nothere";
    let (request, carried) = filer.request(&[bad, TWO], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let line = f.line(&request).expect("held");
    assert!(
        line.contains("\"One\" was refused: bead: --depends-on sp-nothere: no such bead")
            && line.contains("held back behind it: \"Two\""),
        "{line}"
    );
    assert!(filer.items().is_empty());
    assert_eq!(f.filings(), 1);
    filer.ok(&["create-bead", "sp-other", "--repo", "demo", "--ready"]);
    f.again();
    assert_eq!(f.filings(), 1, "the request is unchanged");
    let again = "### Draft: One\n\n## Build\nthe first thing\nDepends: none";
    filer.ok(&["work", &request, "note", again, "--writer", "session"]);
    filer.judge(&request);
    f.again();
    assert_eq!(filer.items().len(), 2);
    assert_eq!(f.line(&request), None);
}

#[test_id(t1rbldf)]
#[test]
fn a_draft_already_filed_is_not_filed_again_after_a_lost_answer_or_a_filing_by_hand() {
    let filer = Filer::new("skuld-drafts-once");
    let (_, carried) = filer.request(&[ONE, TWO], false);
    let mut first = filing_world(&filer, carried);
    first.lose.store(true, Ordering::SeqCst);
    first.w.woken();
    assert_eq!(filer.items().len(), 1, "the first filing was made");
    let mut resumed = filing_world(&filer, carried);
    resumed.w.woken();
    assert_eq!(filer.items().len(), 2);
    resumed.again();
    assert_eq!(filer.items().len(), 2);

    let (hand, carried) = filer.request(&[BY_HAND], false);
    filer.concierge(&[
        "file", "By hand", "--for", "builder", "--repo", "demo", "--priority", "1", "--drafted-by",
        &hand,
    ]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.items().len(), 3);
    assert_eq!(f.filings(), 0);
}

#[test_id(twoqpvy)]
#[test]
fn a_filing_that_failed_without_a_refusal_is_made_again_after_a_cadence() {
    let filer = Filer::new("skuld-drafts-retry");
    let (request, carried) = filer.request(&[ONE], false);
    let mut f = filing_world(&filer, carried);
    f.down.store(true, Ordering::SeqCst);
    f.w.woken();
    let line = f.line(&request).expect("held");
    assert!(!line.contains("refused") && filer.items().is_empty(), "{line}");
    f.down.store(false, Ordering::SeqCst);
    f.w.rig.advance(sd::CADENCE_MS).expect("the retry wake");
    assert_eq!(filer.items().len(), 1);
    assert_eq!(f.filings(), 2);
    assert_eq!(f.line(&request), None);
}

#[test_id(turde5l)]
#[test]
fn a_filing_whose_answer_was_lost_is_announced_by_the_next_look() {
    let filer = Filer::new("skuld-drafts-late");
    let (request, carried) = filer.request(&[ONE], false);
    let mut f = filing_world(&filer, carried);
    f.lose.store(true, Ordering::SeqCst);
    f.w.woken();
    let id = filer.filed_as(&request, "One");
    assert!(f.said().is_empty());
    f.lose.store(false, Ordering::SeqCst);
    f.w.rig.advance(sd::CADENCE_MS).expect("the retry wake");
    let said = f.said();
    assert!(said.len() == 1 && said[0].contains(&id), "{said:?}");
    assert_eq!(filer.items().len(), 1);
}

#[test_id(turdeqz)]
#[test]
fn a_draft_recorded_filed_before_its_express_mark_was_written_is_marked_by_the_next_call() {
    let filer = Filer::new("skuld-drafts-half");
    let (request, _) = filer.request(&[ONE], true);
    let half = filer.create("One", "plan,repo:demo", "1");
    let mark = format!("{}={half}", drafts::draft_key(drafts::DraftMark::Filed, "One"));
    filer.ok(&["content", "update", &request, "--set-metadata", &mark]);
    filer.ok(&["work", "-", "skuld-file", &request, "One", "--actor", drafts::FILER]);
    assert!(filer.express(&half));
}

#[test_id(tex2omd)]
#[test]
fn the_cutoff_a_first_look_journals_survives_a_restart_and_keeps_an_older_done_request_out() {
    let filer = Filer::new("skuld-drafts-cutoff");
    let (request, carried) = filer.request(&[ONE], false);
    let mut before = filing_world(&filer, carried);
    before.down.store(true, Ordering::SeqCst);
    before.w.woken();
    assert!(before.line(&request).is_some(), "a line to be left standing");

    let mut f = unstarted_filing_world(&filer);
    f.w.resumed_with(&[
        ("through", head_of(&filer.ok(&["event-seq", "--head"])).to_string()),
        ("watch", before.w.watch()),
        (concat!("catch", "up"), r#"{"done":false,"waiting":[]}"#.into()),
    ]);
    // Epoch milliseconds after anything the served store stamps.
    f.w.rig.clock.advance_to(4_000_000_000_000);
    f.w.woken();
    assert_eq!(f.w.published()[0]["clear"], serde_json::json!([request]));
    assert_eq!(f.w.cutoff(), "4000000000");

    f.w.rig.clock.advance_to(5_000_000_000_000);
    f.w.restarted();
    filer.ok(&["work", &request, "note", "a later remark", "--writer", "session"]);
    f.again();
    assert_eq!(f.filings(), 0);
    assert!(filer.items().is_empty());
    assert_eq!(f.line(&request), None);
    assert_eq!(f.w.cutoff(), "4000000000");
}

#[test_id(t0og8mh)]
#[test]
fn a_gaps_request_gets_its_redraft_filed_with_every_failing_row_and_its_drafts_declined() {
    let filer = Filer::new("skuld-drafts-redraft");
    let (request, carried) = filer.gapped(&[ONE, TWO], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let filed = filer.redrafts_of(&request);
    assert_eq!(filed.len(), 1, "{filed:?} {:?}", f.w.published());
    let redraft = &filed[0];
    let issue = filer.issue(redraft);
    assert_eq!(issue["title"], "Plan the work", "{issue}");
    assert_eq!(issue["priority"], 1, "{issue}");
    assert!(issue["labels"].to_string().contains("repo:demo"), "{issue}");
    assert!(!filer.express(redraft));
    let body = issue["description"].as_str().expect("a body");
    // The fixture's repository meets no landing contract, so `bead.sh` notes its override on top.
    let filed_body = body.lines().find(|l| {
        !(l.is_empty() || l.starts_with("Contract considered:") || l.starts_with("cannot tell whether"))
    });
    assert_eq!(filed_body, Some(format!("Redraft of: {request}").as_str()), "{body}");
    assert!(body.contains("The lantern must be trimmed before dusk."), "{body}");
    assert!(body.contains(&format!("## Source-check gaps ({request})")), "{body}");
    assert!(body.contains(&format!("work source-verdict show {request}")), "{body}");
    let rows = drafts::source_check::failing_rows(&ledger());
    assert_eq!(rows.len(), 7);
    for row in rows {
        assert!(body.contains(&row), "{row}\n{body}");
    }
    for title in ["One", "Two"] {
        assert_eq!(filer.declined(&request, title), format!("redrafted as {redraft} after source-check gaps 2"), "{title}");
    }
    let said = f.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains(&request) && said[0].contains(redraft) && said[0].contains("\"One\"") && said[0].contains("\"Two\""),
        "{said:?}"
    );
    assert_eq!(f.line(&request), None);
    assert!(filer.items().is_empty());
}

#[test_id(twhfydj)]
#[test]
fn neither_a_later_look_nor_a_lost_answer_files_a_second_redraft() {
    let filer = Filer::new("skuld-drafts-redraft-lost");
    let (request, carried) = filer.gapped(&[ONE], true);
    let mut f = filing_world(&filer, carried);
    f.lose.store(true, Ordering::SeqCst);
    f.w.woken();
    assert_eq!(filer.redrafts_of(&request).len(), 1, "the filing was made");
    assert!(f.said().is_empty());
    f.lose.store(false, Ordering::SeqCst);
    f.w.restarted();
    f.again();
    let filed = filer.redrafts_of(&request);
    assert_eq!(filed.len(), 1, "{filed:?}");
    assert!(filer.express(&filed[0]), "an express request's redraft is express");
    assert!(filer.declined(&request, "One").contains(&filed[0]));
    let said = f.said();
    assert!(said.len() == 1 && said[0].contains(&filed[0]), "{said:?}");
    f.again();
    assert_eq!(filer.redrafts_of(&request).len(), 1);
    assert_eq!(f.said().len(), 1);
    assert_eq!(f.line(&request), None);
}

#[test_id(t8kwhff)]
#[test]
fn a_redraft_filed_by_hand_is_not_filed_again_and_the_drafts_are_declined_against_it() {
    let filer = Filer::new("skuld-drafts-redraft-hand");
    let (request, carried) = filer.gapped(&[ONE, TWO], false);
    filer.concierge(&[
        "file", "Plan the work", "--for", "skuld", "--repo", "demo", "--priority", "1",
        "--redraft-of", &request, "--no-issue",
    ]);
    let hand = filer.redrafts_of(&request);
    assert_eq!(hand.len(), 1);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.redrafts_of(&request), hand);
    for title in ["One", "Two"] {
        assert!(filer.declined(&request, title).contains(&hand[0]), "{title}: {:?}", f.w.published());
    }
    let said = f.said();
    assert!(said.len() == 1 && said[0].contains(&hand[0]), "{said:?}");
    assert_eq!(f.line(&request), None);
}

#[test_id(thi7kln)]
#[test]
fn a_filing_whose_answer_was_lost_before_a_restart_is_still_announced() {
    let filer = Filer::new("skuld-drafts-late-restart");
    let (request, carried) = filer.request(&[ONE], false);
    let mut f = filing_world(&filer, carried);
    f.lose.store(true, Ordering::SeqCst);
    f.w.woken();
    let id = filer.filed_as(&request, "One");
    f.lose.store(false, Ordering::SeqCst);
    f.w.restarted();
    f.again();
    let said = f.said();
    assert!(said.len() == 1 && said[0].contains(&id), "{said:?}");
    assert_eq!(filer.items().len(), 1);
}

#[test_id(tjpglxe)]
#[test]
fn a_steward_return_does_not_stand_as_the_redraft_of_the_drafts_the_source_check_sends_back() {
    let filer = Filer::new("skuld-drafts-redraft-returned");
    let (request, carried) = filer.gapped(&[ONE, TWO, THREE], false);
    let one = filer.returned(&request, "One");
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let redrafts = filer.redrafts_of(&request);
    assert_eq!(redrafts.len(), 2, "{redrafts:?} {:?}", f.w.published());
    let all = redrafts.iter().find(|r| **r != one).expect("a second redraft");
    let issue = filer.issue(all);
    assert_eq!(issue["title"], "Plan the work", "{issue}");
    let body = issue["description"].as_str().expect("a body").to_string();
    assert_eq!(drafts::source_check::drafts_named(&body), ["Two", "Three"], "{body}");
    filer.assert_declined_drafts_are_named(&request, &["One", "Two", "Three"]);
    assert_eq!(f.line(&request), None);
    f.again();
    assert_eq!(filer.redrafts_of(&request).len(), 2);
}

#[test_id(t6x42et)]
#[test]
fn a_claimed_redraft_is_not_answered_as_covering_the_drafts_it_does_not_name() {
    let filer = Filer::new("skuld-drafts-redraft-claimed");
    let (request, carried) = filer.gapped(&[ONE, TWO, THREE], false);
    let one = filer.returned(&request, "One");
    filer.ok(&["create-bead", &one, "--repo", "demo", "--ready"]);
    filer.event(&one, r#"{"Claim":{"holder":"skuld-1","lease_until":4102444800,"persona":"skuld"}}"#);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    for title in ["Two", "Three"] {
        assert!(!filer.declined(&request, title).contains(&one), "{title}: {:?}", f.w.published());
    }
    filer.assert_declined_drafts_are_named(&request, &["One", "Two", "Three"]);
}

#[test_id(tgbiob0)]
#[test]
fn an_issue_backed_requests_gapped_draft_is_redrafted_and_declined_and_never_filed() {
    let filer = Filer::new("skuld-drafts-redraft-issue");
    let (request, carried) = filer.gapped(&[ONE], false);
    filer.ok(&["content", "update", &request, "--external-ref", "github:o/r#7"]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let filed = filer.redrafts_of(&request);
    assert_eq!(filed.len(), 1, "{:?}", f.w.published());
    assert_eq!(filer.issue(&filed[0])["external_ref"], "github:o/r#7");
    assert!(filer.declined(&request, "One").contains(&filed[0]));
    assert!(filer.items().is_empty());
}

#[test_id(txfjtb1)]
#[test]
fn a_redraft_that_still_has_gaps_is_redrafted_once_more_naming_the_first_origin() {
    let filer = Filer::new("skuld-drafts-redraft-second");
    let origin = filer.create("Plan the work", "repo:demo,skuld", "1");
    let brief = format!("Redraft of: {origin}\n\n{BRIEF}");
    let id = filer.create_with("Plan the work", "repo:demo,skuld", "1", &brief);
    let carried = filer.done_after(&id, &[ONE], false, drafts::source_check::Call::Gaps(2), ledger());
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let filed: Vec<String> = filer.redrafts_of(&id).into_iter().filter(|r| *r != origin).collect();
    assert_eq!(filed.len(), 1, "{:?}", f.w.published());
    let body = filer.issue(&filed[0])["description"].as_str().expect("a body").to_string();
    let named: Vec<&str> = body.lines().filter(|l| l.starts_with("Redraft of:")).collect();
    assert_eq!(named, [format!("Redraft of: {origin}")], "{body}");
    assert!(filer.declined(&id, "One").contains(&filed[0]));
    f.again();
    assert_eq!(filer.redrafts_of(&id).len(), 2);
}

#[test_id(t9dgehh)]
#[test]
fn a_redraft_bead_sh_refuses_keeps_the_request_held_naming_the_refusal() {
    let filer = Filer::new("skuld-drafts-redraft-refused");
    let id = filer.create_with("Plan the work", "repo:demo,skuld", "1", "## Build\nthe forbidden phrase");
    let carried = filer.done_after(&id, &[ONE], false, drafts::source_check::Call::Gaps(2), ledger());
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let line = f.line(&id).expect("held");
    assert!(line.contains("the redraft request was refused:"), "{line}");
    assert!(filer.redrafts_of(&id).is_empty());
    assert!(filer.declined(&id, "One").is_empty());
    assert_eq!(f.filings(), 1);
    f.again();
    assert_eq!(f.filings(), 1, "the request is unchanged");
}

#[test_id(tcnl7m0)]
#[test]
fn a_contract_fix_requests_redraft_is_filed_as_one_and_no_other_is_admitted() {
    for (tag, labels, fixes) in [
        ("skuld-drafts-redraft-fix", "repo:demo,repo-contract-fix,skuld", true),
        ("skuld-drafts-redraft-nofix", "repo:demo,skuld", false),
    ] {
        let filer = Filer::enforcing_contract(tag);
        let id = filer.create_with("Plan the work", labels, "1", BRIEF);
        let carried = filer.done_after(&id, &[ONE], false, drafts::source_check::Call::Gaps(2), ledger());
        let mut f = filing_world(&filer, carried);
        f.w.woken();
        let filed = filer.redrafts_of(&id);
        if fixes {
            assert_eq!(filed.len(), 1, "{filed:?} {:?}", f.w.published());
            let labels = filer.issue(&filed[0])["labels"].to_string();
            assert!(labels.contains("repo-contract-fix"), "{labels}");
        } else {
            let line = f.line(&id).expect("held");
            assert!(line.contains("demo does not meet the landing contract"), "{line}");
            assert!(filed.is_empty(), "{filed:?}");
        }
    }
}

/// What `content show` prints for a request labelled `extra` too, its draft not yet judged.
fn unjudged_request(extra: &[&str]) -> (String, String) {
    let mut book = drafts::notes::Notebook {
        notes: "### Draft: A\n\nthe text".into(),
        ..Default::default()
    };
    book.write("dwarf", "Released by dwarf: waits on its answer.");
    let metadata = book.metadata.clone();
    let session = drafts::Session::read(&book.notes, &metadata).expect("the notes read");
    let owed = drafts::source_check::fingerprint(&drafts::source_check::judgeable(&session, &metadata));
    let labels: Vec<&str> = ["skuld", "repo:spira"].iter().chain(extra).copied().collect();
    let shown = serde_json::json!([{"title": "Plan the work", "priority": 2,
        "labels": labels, "notes": book.notes, "metadata": metadata}])
    .to_string();
    (shown, owed)
}

fn pass_filings(w: &World) -> Vec<Vec<String>> {
    w.rig
        .requested()
        .iter()
        .filter_map(|q| decider::store_argv(&q.input))
        .filter(|argv| argv[0] == "work" && argv[2] == "file")
        .collect()
}

fn rostered_done_request(tag: &str) -> (LcStore, u64) {
    let store = LcStore::serving_with(tag, &[("SPIRA_RUNES", FILING_ROSTER)]);
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    (store, carried)
}

#[test_id(tfmx7u9)]
#[test]
fn a_contract_fix_requests_pass_is_filed_as_one_and_no_other_is() {
    for (tag, extra, fixes) in [
        ("skuld-drafts-fix", &["repo-contract-fix"][..], true),
        ("skuld-drafts-nofix", &[][..], false),
    ] {
        let (store, carried) = rostered_done_request(tag);
        let mut w = world(&store, unjudged_request(extra).0);
        w.resumed_from(carried, "{}");
        w.woken();
        let filed = pass_filings(&w);
        assert_eq!(filed.len(), 1, "{filed:?}");
        assert_eq!(filed[0].iter().any(|a| a == "--contract-fix"), fixes, "{filed:?}");
    }
}

/// The request `sp-r`, restored with a filing made at `ready` and never answered.
fn restored_filing(tag: &str, ready: i64, now_ms: u64) -> (LcStore, World) {
    let (store, _) = rostered_done_request(tag);
    let (shown, owed) = unjudged_request(&[]);
    let mut w = world_answering(&store, shown, Err("no answer"));
    w.rig.clock.advance_to(now_ms);
    let filing = serde_json::json!([{"request": "sp-r", "drafts": owed, "ready": ready}]);
    w.resumed_with(&[
        ("through", head(&store).to_string()),
        ("watch", "{}".into()),
        ("cutoff", "0".into()),
        ("filing", filing.to_string()),
    ]);
    (store, w)
}

fn journaled_filings(w: &World) -> Vec<sd::Filing> {
    let row = (sd::NAME.to_string(), "filing".to_string());
    let value = w.rig.journal.state_row(&row).expect("the filings are journaled").value;
    serde_json::from_str(&value).expect("the filings parse")
}

#[test_id(thh3gcs)]
#[test]
fn a_restored_filing_past_its_deadline_is_made_again_on_the_first_look() {
    let (_store, mut w) = restored_filing("skuld-drafts-overdue", 100, 10_000_000);
    w.woken();
    assert_eq!(pass_filings(&w).len(), 1);
    let standing = journaled_filings(&w);
    assert!(matches!(&standing[..], [f] if f.request == "sp-r" && f.ready == 10_000), "{standing:?}");
}

#[test_id(thp4l6c)]
#[test]
fn a_restored_filing_inside_its_deadline_is_left_until_then() {
    let (_store, mut w) = restored_filing("skuld-drafts-waiting", 9_990, 10_000_000);
    w.woken();
    assert!(pass_filings(&w).is_empty());
    w.rig.advance(sd::CADENCE_MS + 10_000).expect("the deadline wake");
    assert_eq!(pass_filings(&w).len(), 1);
}

/// A DONE request on `demo`, a repository that meets no landing contract, its draft unjudged.
fn unjudged_demo(filer: &Filer, labels: &str) -> (String, u64) {
    let id = filer.create("Plan the work", labels, "1");
    filer.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    filer.ok(&["work", &id, "note", ONE, "--writer", "session"]);
    let carried = head_of(&filer.ok(&["event-seq", "--head"]));
    filer.event(&id, r#"{"Done":{"delivers":"the drafts"}}"#);
    (id, carried)
}

#[test_id(ticv7r3)]
#[test]
fn a_pass_the_contract_guard_refuses_is_named_and_filed_again_only_for_new_drafts() {
    let filer = Filer::enforcing_contract("skuld-drafts-pass-refused");
    let (request, carried) = unjudged_demo(&filer, "repo:demo,skuld");
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    f.w.rig.advance(sd::CADENCE_MS).expect("the look that says so");
    assert_eq!(f.filings(), 1);
    let line = f.line(&request).expect("held");
    assert!(line.contains("filing was refused:") && line.contains("landing contract"), "{line}");
    assert!(journaled_filings(&f.w).is_empty());
    f.again();
    assert_eq!(f.filings(), 1, "nothing changed");
    filer.ok(&["work", &request, "note", "### Draft: More\n\nmore", "--writer", "session"]);
    f.again();
    assert_eq!(f.filings(), 2);
}

#[test_id(tcan9dc)]
#[test]
fn a_contract_fix_requests_pass_is_admitted_and_recorded_on_it() {
    let filer = Filer::enforcing_contract("skuld-drafts-pass-fix");
    let (request, carried) = unjudged_demo(&filer, "repo:demo,repo-contract-fix,skuld");
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let recorded = filer.issue(&request)["metadata"][drafts::source_check::PASS_KEY]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| panic!("no pass recorded: {:?}", f.w.published()));
    let pass = recorded.split('@').next().expect("an id");
    let labels = filer.issue(pass)["labels"].to_string();
    assert!(labels.contains("repo-contract-fix"), "{labels}");
}

impl Filer {
    /// A Skuld request made from `from` by `by`, as `bead.sh file --redraft-of` records it.
    fn redrafted(&self, origin: &str, from: &str, by: &str) -> String {
        let brief = format!("Redraft of: {origin}\nRedrafted from: {from}\nRedrafted by: {by}\n\n{BRIEF}");
        self.create_with("Plan the work", "repo:demo,skuld", "1", &brief)
    }

    /// A chain of Spira's own redrafts standing at round 3 with gaps: `(origin, round 2, round 3)`.
    fn round_three(&self, issue: Option<&str>) -> (String, String, String) {
        let origin = self.create_with("Plan the work", "repo:demo,skuld", "1", BRIEF);
        if let Some(issue) = issue {
            self.ok(&["content", "update", &origin, "--external-ref", issue]);
        }
        let second = self.redrafted(&origin, &origin, "spira");
        let third = self.redrafted(&origin, &second, "spira");
        (origin, second, third)
    }

    /// The Concierge's correction of `request`, with its first draft sent back with gaps.
    fn correction_with_gaps(&self, request: &str, title: &str, issue: bool) -> (String, u64) {
        let before = self.redrafts_of("");
        let mut filing = vec![
            "file", title, "--for", "skuld", "--repo", "demo", "--priority", "1",
            "--redraft-of", request,
        ];
        filing.extend((!issue).then_some("--no-issue"));
        self.concierge(&filing);
        let correction = self
            .redrafts_of("")
            .into_iter()
            .find(|id| !before.contains(id))
            .expect("the correction");
        let body = self.issue(&correction)["description"].as_str().unwrap_or("").to_string();
        assert!(body.contains("Redrafted by: concierge"), "{body}");
        let carried = self.gap(&correction);
        (correction, carried)
    }

    fn gap(&self, id: &str) -> u64 {
        self.done_after(id, &[ONE], false, drafts::source_check::Call::Gaps(2), ledger())
    }

    /// The members of the chain whose Spira-made redraft was filed from `from`.
    fn redrafts_from(&self, from: &str) -> Vec<String> {
        self.redrafts_of("")
            .into_iter()
            .filter(|id| {
                self.issue(id)["description"].as_str().unwrap_or("").contains(&format!("Redrafted from: {from}\n"))
            })
            .collect()
    }
}

fn asks(f: &Filing) -> Vec<Vec<String>> {
    f.called.lock().unwrap().iter().filter(|a| a.get(2).is_some_and(|v| v == "ask")).cloned().collect()
}

#[test_id(tkmqrqw)]
#[test]
fn a_correction_the_concierge_files_of_a_round_three_request_is_redrafted_not_asked_about() {
    for corrections in [1, 2] {
        let filer = Filer::new(&format!("skuld-drafts-correct-{corrections}"));
        let (origin, _, third) = filer.round_three(Some("github:o/r#7"));
        for part in 0..corrections {
            let (correction, carried) = filer.correction_with_gaps(&third, &format!("Plan the work, part {part}"), true);
            let mut f = filing_world(&filer, carried);
            f.w.woken();
            let filed = filer.redrafts_from(&correction);
            assert_eq!(filed.len(), 1, "{:?}", f.w.published());
            assert!(asks(&f).is_empty(), "{:?}", asks(&f));
            let body = filer.issue(&correction)["description"].as_str().unwrap().to_string();
            assert_eq!(drafts::source_check::redraft_of(&body), Some(origin.as_str()), "{body}");
            assert_eq!(filer.issue(&correction)["external_ref"], "github:o/r#7");
            assert_eq!(filer.issue(&filed[0])["external_ref"], "github:o/r#7");
            assert!(filer.issue(&filed[0])["description"].as_str().unwrap().contains("Redrafted by: spira"));
        }
    }
}

#[test_id(tot9hzy)]
#[test]
fn gaps_at_the_third_round_of_a_correction_raise_one_ask_naming_only_that_count() {
    let filer = Filer::new("skuld-drafts-correct-count");
    let (_, second, third) = filer.round_three(None);
    let (correction, carried) = filer.correction_with_gaps(&third, "Plan the work", false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let two = filer.redrafts_from(&correction).pop().expect("round 2");
    let carried = filer.gap(&two);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let three = filer.redrafts_from(&two).pop().expect("round 3");
    assert!(asks(&f).is_empty());
    let carried = filer.gap(&three);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let asked = asks(&f);
    assert_eq!(asked.len(), 1, "{asked:?}");
    let said = asked[0].join(" ");
    assert!(said.contains("round 3"), "{said}");
    for member in [&correction, &two, &three] {
        assert!(said.contains(member.as_str()), "{member}: {said}");
    }
    for before in [&second, &third] {
        assert!(!said.contains(before.as_str()), "{before}: {said}");
    }
    let line = f.line(&three).expect("held");
    assert!(line.contains("round 3 of a chain"), "{line}");
    for member in [&correction, &two] {
        assert!(line.contains(member.as_str()), "{member}: {line}");
    }
    for before in [&second, &third] {
        assert!(!line.contains(before.as_str()), "{before}: {line}");
    }
    assert!(filer.redrafts_from(&three).is_empty());
}

#[test_id(t8wfblb)]
#[test]
fn a_chain_only_spira_redrafts_still_stops_at_round_three_with_one_ask() {
    let filer = Filer::new("skuld-drafts-spira-only");
    let origin = filer.create_with("Plan the work", "repo:demo,skuld", "1", BRIEF);
    let mut at = origin.clone();
    let mut carried = filer.gap(&at);
    for _ in 0..2 {
        let mut f = filing_world(&filer, carried);
        f.w.woken();
        assert!(asks(&f).is_empty());
        at = filer.redrafts_from(&at).pop().expect("a redraft");
        carried = filer.gap(&at);
    }
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(asks(&f).len(), 1, "{:?}", asks(&f));
    assert!(filer.redrafts_from(&at).is_empty());
}

const OWES: &str = "### Draft: One\n\n## Build\nthe first thing\nBefore filing: write sop-x with `sop write`; by the Concierge\nDepends: none";

impl Filer {
    fn without_source_check(tag: &str) -> Filer {
        Filer(FilingStore::serving(tag, &[("SPIRA_RUNES", r#"["builder","skuld"]"#), ("SPIRA_SKULD_LABEL", "skuld")]))
    }

    fn body(&self, id: &str) -> String {
        self.issue(id)["description"].as_str().unwrap_or("").to_string()
    }

    fn owed_done(&self, request: &str, title: &str) {
        self.concierge(&["owed-done", "--request", request, "--title", title, "--did", "wrote it"]);
    }

    fn held(&self, id: &str) -> bool {
        self.row(id)["holds"].to_string().contains("manual")
    }

    /// A follow-up titled `One` and the DONE request reviewing it, with the revision before it ended.
    fn reviewed(&self, express: bool) -> (String, String, u64) {
        let request = self.create("Plan the work", "repo:demo,skuld", "1");
        self.ok(&["create-bead", &request, "--repo", "demo", "--ready"]);
        self.ok(&["work", &request, "note", OWES, "--writer", "session"]);
        let item = self.create("One", "plan,repo:demo", "1");
        self.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
        if express {
            self.ok(&["express", &item]);
        }
        self.ok(&["content", "dep", "add", &item, &request, "--type", "blocks"]);
        let carried = head_of(&self.ok(&["event-seq", "--head"]));
        self.ok(&["work", &request, "done", "--delivers", "the drafts", "--actor", "skuld"]);
        (request, item, carried)
    }
}

/// `named`: the source check no longer stands before the step, so the line names it.
fn assert_waiting_then_applied(filer: &Filer, request: &str, item: &str, carried: u64, named: bool) {
    let mut f = filing_world(filer, carried);
    f.w.woken();
    assert!(!filer.body(item).contains("the first thing"), "{}", filer.body(item));
    assert!(filer.held(item), "{}", filer.row(item));
    let line = f.line(request).expect("held");
    let says = line.contains("write sop-x") && line.contains("by the Concierge") && line.contains(&format!("bead.sh owed-done --request {request} --title \"One\" --did"));
    assert_eq!(says, named, "{line}");
    filer.owed_done(request, "One");
    f.again();
    assert!(filer.body(item).contains("the first thing"), "{} {:?}", filer.body(item), f.w.published());
    assert!(!filer.held(item), "{}", filer.row(item));
    assert_eq!(f.line(request), None);
}

#[test_id(t3al94l)]
#[test]
fn a_draft_that_owes_a_step_is_held_with_its_command_and_filed_once_it_is_recorded() {
    let filer = Filer::new("skuld-drafts-owed");
    let (request, carried) = filer.request(&[OWES, TWO, BY_HAND], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.items().len(), 1, "{:?}", f.w.published());
    filer.filed_as(&request, "By hand");
    let line = f.line(&request).expect("held");
    assert!(
        line.contains("\"One\"")
            && line.contains("write sop-x with `sop write`")
            && line.contains("by the Concierge")
            && line.contains("held back behind it: \"Two\"")
            && line.contains(&format!("bead.sh owed-done --request {request} --title \"One\" --did")),
        "{line}"
    );
    filer.owed_done(&request, "One");
    f.again();
    let (one, two) = (filer.filed_as(&request, "One"), filer.filed_as(&request, "Two"));
    assert_eq!(blocks(&filer.issue(&two)), [one]);
    assert_eq!(filer.items().len(), 3);
    assert_eq!(f.line(&request), None);
}

#[test_id(t7d0nlf)]
#[test]
fn a_replacement_that_owes_a_step_is_applied_only_once_it_is_recorded() {
    let filer = Filer::new("skuld-drafts-owed-replace");
    let item = filer.create("Ready one", "repo:demo,plan,spira", "2");
    filer.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    let replace = format!("### Replace {item}: Ready one\n\n## Build\nthe new body\nBefore filing: write sop-x; by the Concierge");
    let (request, carried) = filer.request(&[&replace], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let by_hand = filer.run(|| {
        let mut c = filer.command(&filer.dir().join("release/spira/bead.sh"));
        c.env("SPIRA_CONCIERGE", "1").args(["amend", &item, "--replace", "--drafted-by", &request]);
        c
    });
    let said = String::from_utf8_lossy(&by_hand.stderr).into_owned();
    assert_eq!(by_hand.status.code(), Some(2), "{said}");
    assert!(said.contains("write sop-x") && said.contains("owed-done"), "{said}");
    assert!(!filer.body(&item).contains("the new body"), "{}", filer.body(&item));
    assert!(f.line(&request).expect("held").contains("owed-done"));
    filer.owed_done(&request, "Ready one");
    f.again();
    assert!(filer.body(&item).contains("the new body"), "{}", filer.body(&item));
    assert_eq!(f.line(&request), None);
}

#[test_id(tiif5i9)]
#[test]
fn a_review_that_owes_a_step_waits_at_done_without_a_source_check() {
    let filer = Filer::without_source_check("skuld-drafts-owed-nocheck");
    let (request, item, carried) = filer.reviewed(false);
    assert_waiting_then_applied(&filer, &request, &item, carried, true);
}

#[test_id(tauhckm)]
#[test]
fn a_review_of_an_express_follow_up_that_owes_a_step_waits_at_done() {
    let filer = Filer::new("skuld-drafts-owed-express");
    let (request, item, carried) = filer.reviewed(true);
    assert_waiting_then_applied(&filer, &request, &item, carried, false);
}

#[test_id(tzxmh9e)]
#[test]
fn a_matched_review_that_owes_a_step_waits_through_skuld_apply() {
    let filer = Filer::new("skuld-drafts-owed-match");
    let (request, item, carried) = filer.reviewed(false);
    filer.judge(&request);
    filer.ok(&["skuld-apply", &request]);
    assert_waiting_then_applied(&filer, &request, &item, carried, true);
}

#[test_id(tzcfvev)]
#[test]
fn an_overrule_does_not_file_a_draft_before_its_step_is_recorded() {
    let filer = Filer::new("skuld-drafts-owed-overrule");
    let (request, carried) = filer.gapped(&[OWES], false);
    let shown = filer.issue(&request);
    let metadata = shown["metadata"].as_object().cloned().unwrap_or_default();
    let session = drafts::Session::read(shown["notes"].as_str().unwrap(), &metadata).expect("the notes read");
    let overrule = drafts::source_check::Overruled {
        judged: drafts::source_check::judgeable(&session, &metadata),
        why: "as written".into(),
        by: "operator".into(),
        authority: "operator".into(),
    };
    let pair = format!("{}={}", overrule.key(), overrule.encode());
    filer.ok(&["content", "update", &request, "--set-metadata", &pair]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert!(filer.items().is_empty(), "{:?}", f.w.published());
    assert!(f.line(&request).expect("held").contains("owed-done"));
    filer.owed_done(&request, "One");
    f.again();
    assert_eq!(filer.items().len(), 1, "{:?}", f.w.published());
}

const A_ISSUE: &str = "github:o/demo#1";
const B_ISSUE: &str = "github:o/demo#2";
const DROP: &str = r#"{"Drop":{"reason":"unwanted"}}"#;
const SUPERSEDE: &str = r#"{"Supersede":{"by":"sp-another"}}"#;

fn waiting(title: &str, on: &str) -> String {
    format!("### Draft: {title}\n\n## Build\nthe dependent thing\nDepends: {on}")
}

fn drafted(title: &str) -> String {
    format!("### Draft: {title}\n\n## Build\nwork named {title}\nDepends: none")
}

impl Filer {
    /// A Skuld request with the brief `brief`, sourced from `issue` where one is given, holding
    /// `notes`, not yet done.
    fn opened(&self, issue: Option<&str>, brief: &str, notes: &[&str]) -> String {
        let id = self.create_with("Plan the work", "repo:demo,skuld", "1", brief);
        if let Some(issue) = issue {
            self.ok(&["content", "update", &id, "--external-ref", issue]);
        }
        self.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
        for note in notes {
            self.ok(&["work", &id, "note", note, "--writer", "session"]);
        }
        id
    }

    /// An [`opened`](Self::opened) request the source check matched, then done; with the
    /// revision read before it ended.
    fn matched(&self, issue: Option<&str>, notes: &[&str]) -> (String, u64) {
        let id = self.opened(issue, BRIEF, notes);
        self.judge(&id);
        (id.clone(), self.finish(&id))
    }

    fn finish(&self, id: &str) -> u64 {
        let carried = head_of(&self.ok(&["event-seq", "--head"]));
        self.event(id, r#"{"Done":{"delivers":"the drafts"}}"#);
        carried
    }

    fn filed_by_hand(&self, request: &str, title: &str) -> String {
        self.concierge(&[
            "file", title, "--for", "builder", "--repo", "demo", "--priority", "1", "--drafted-by",
            request,
        ]);
        self.filed_as(request, title)
    }

    fn unfiled(&self, request: &str, title: &str) -> bool {
        let key = draft_key(DraftMark::Filed, title);
        self.issue(request)["metadata"][&key].as_str().is_none()
    }

    fn edges_of(&self, request: &str, title: &str) -> std::collections::BTreeSet<String> {
        let found = blocks(&self.issue(&self.filed_as(request, title)));
        let once: std::collections::BTreeSet<String> = found.iter().cloned().collect();
        assert_eq!(once.len(), found.len(), "an edge twice: {found:?}");
        once
    }
}

fn set(ids: &[&str]) -> std::collections::BTreeSet<String> {
    ids.iter().map(|i| i.to_string()).collect()
}

#[track_caller]
fn held_line(f: &Filing, request: &str, said: &[&str]) -> String {
    let line = f.line(request).expect("held");
    for part in said {
        assert!(line.contains(part), "{part}: {line}");
    }
    line
}

#[test_id(tbt4y4w)]
#[test]
fn a_draft_naming_an_issues_unfiled_work_is_filed_with_its_edges_when_the_last_of_it_is() {
    let filer = Filer::new("skuld-drafts-waits-issue");
    let theirs = [drafted("First"), drafted("Second"), drafted("Third")];
    let b = filer.opened(Some(B_ISSUE), BRIEF, &[&theirs[0], &theirs[1], &theirs[2]]);
    let carried = filer.finish(&b);
    let (a, _) = filer.matched(Some(A_ISSUE), &[&waiting("After", B_ISSUE)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    held_line(&f, &a, &["\"After\" waits for", B_ISSUE, "\"First\", \"Second\", \"Third\""]);
    assert!(filer.unfiled(&a, "After"));
    filer.judge(&b);
    f.again();
    let items: Vec<String> = ["First", "Second", "Third"].map(|t| filer.filed_as(&b, t)).to_vec();
    assert_eq!(filer.edges_of(&a, "After"), items.into_iter().collect());
    assert_eq!(f.line(&a), None);
    let about_a: Vec<Vec<String>> = f
        .called
        .lock()
        .unwrap()
        .iter()
        .filter(|argv| argv.iter().any(|word| word.contains(&a)))
        .cloned()
        .collect();
    assert_eq!(about_a.len(), 1, "no redraft, pass or ask: {about_a:?}");
    assert_eq!(about_a[0][2], "skuld-file", "{about_a:?}");
}

#[test_id(t2gvgcg)]
#[test]
fn a_reference_by_request_id_waits_for_all_of_it_and_one_with_a_title_only_for_that_draft() {
    let filer = Filer::new("skuld-drafts-waits-id");
    let title = "Say \"go\", then stop";
    let said = drafted(title);
    let other = waiting("Other", "sp-nothere");
    let (b, carried) = filer.matched(None, &[&said, &other]);
    let named = format!("{b} \"Say \\\"go\\\", then stop\"");
    let (titled, _) = filer.matched(None, &[&waiting("By title", &named)]);
    let (whole, _) = filer.matched(None, &[&waiting("Whole", &b)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let first = filer.filed_as(&b, title);
    assert_eq!(filer.edges_of(&titled, "By title"), set(&[&first]));
    held_line(&f, &whole, &["\"Whole\" waits for", &b, "has not filed \"Other\""]);
    assert!(filer.unfiled(&whole, "Whole"));
    filer.ok(&["work", &b, "note", &drafted("Other"), "--writer", "session"]);
    filer.judge(&b);
    f.again();
    let second = filer.filed_as(&b, "Other");
    assert_eq!(filer.edges_of(&whole, "Whole"), set(&[&first, &second]));
}

#[test_id(tn61f1i)]
#[test]
fn a_reference_to_an_issue_with_no_request_yet_waits_for_one() {
    let filer = Filer::new("skuld-drafts-waits-none-yet");
    let (a, carried) = filer.matched(None, &[&waiting("After", B_ISSUE), &drafted("Free")]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert!(!filer.unfiled(&a, "Free"), "a draft that does not wait is filed");
    held_line(&f, &a, &["\"After\" waits for", B_ISSUE, "no request for it yet"]);
    assert!(filer.unfiled(&a, "After"));
    let (b, _) = filer.matched(Some(B_ISSUE), &[&drafted("Theirs")]);
    f.again();
    let item = filer.filed_as(&b, "Theirs");
    assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));
}

#[test_id(tsgywcz)]
#[test]
fn a_reference_to_a_redrafted_request_resolves_to_what_its_redraft_filed() {
    let filer = Filer::new("skuld-drafts-waits-redraft");
    let (b, _) = filer.matched(None, &[&drafted("Old")]);
    let declined = format!("{}=redrafted", draft_key(DraftMark::Declined, "Old"));
    filer.ok(&["content", "update", &b, "--set-metadata", &declined]);
    let brief = format!(
        "{BRIEF}\n\n{}\n{}",
        drafts::source_check::redraft_line(&b),
        drafts::source_check::from_line(&b)
    );
    let c = filer.opened(None, &brief, &[&drafted("New")]);
    filer.judge(&c);
    let carried = filer.finish(&c);
    let (a, _) = filer.matched(None, &[&waiting("After", &b)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let item = filer.filed_as(&c, "New");
    assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));
}

#[test_id(tp09fmo)]
#[test]
fn a_reference_to_work_that_ended_as_an_amendment_waits_on_the_amended_item() {
    let filer = Filer::new("skuld-drafts-waits-amended");
    let item = filer.create("Old work", "repo:demo,plan,spira", "2");
    filer.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    let amend = format!("### Amend {item}: Old work\n\nmore evidence");
    let (b, _) = filer.matched(None, &[&amend]);
    let (a, carried) = filer.matched(None, &[&waiting("After", &b)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));
}

#[test_id(tbb1cd8)]
#[test]
fn a_reference_to_a_request_done_before_the_decider_read_resolves() {
    let filer = Filer::new("skuld-drafts-waits-earlier");
    let (b, _) = filer.matched(None, &[&drafted("Theirs")]);
    let item = filer.filed_by_hand(&b, "Theirs");
    let (a, carried) = filer.matched(None, &[&waiting("After", &b)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));
    assert_eq!(f.line(&b), None);
}

#[test_id(t442fux)]
#[test]
fn a_request_of_an_issue_that_was_dropped_or_superseded_stands_for_nothing() {
    for (tag, ended) in [("skuld-drafts-void-dropped", DROP), ("skuld-drafts-void-superseded", SUPERSEDE)] {
        let filer = Filer::new(tag);
        let duplicate = filer.opened(Some(B_ISSUE), BRIEF, &[&drafted("Duplicate")]);
        filer.event(&duplicate, ended);
        let (b, _) = filer.matched(Some(B_ISSUE), &[&drafted("Theirs")]);
        let item = filer.filed_by_hand(&b, "Theirs");
        let (a, carried) = filer.matched(None, &[&waiting("After", B_ISSUE)]);
        let mut f = filing_world(&filer, carried);
        f.w.woken();
        assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));
    }
}

#[test_id(tzq8e59)]
#[test]
fn a_reference_to_work_that_only_ended_dropped_says_so_until_a_new_request_is_made() {
    let filer = Filer::new("skuld-drafts-void-only");
    let dropped = filer.opened(Some(B_ISSUE), BRIEF, &[]);
    filer.event(&dropped, DROP);
    let superseded = filer.opened(None, BRIEF, &[]);
    filer.event(&superseded, SUPERSEDE);
    let (by_issue, carried) = filer.matched(None, &[&waiting("By issue", B_ISSUE)]);
    let (by_id, _) = filer.matched(None, &[&waiting("By id", &superseded)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    held_line(&f, &by_issue, &[B_ISSUE, "can never resolve", "DROPPED", "bead.sh decline-draft"]);
    held_line(&f, &by_id, &[&superseded, "can never resolve", "SUPERSEDED", "bead.sh decline-draft"]);
    assert!(filer.items().is_empty());
    let (b, _) = filer.matched(Some(B_ISSUE), &[&drafted("Theirs")]);
    f.again();
    let item = filer.filed_as(&b, "Theirs");
    assert_eq!(filer.edges_of(&by_issue, "By issue"), set(&[&item]));
    assert!(filer.unfiled(&by_id, "By id"));
}

#[test_id(tzgq4ui)]
#[test]
fn a_reference_that_can_never_resolve_is_named_with_its_reason_and_way_out() {
    let filer = Filer::new("skuld-drafts-never");
    let (empty, _) = filer.matched(None, &[&drafted("Gone")]);
    let declined = format!("{}=a duplicate", draft_key(DraftMark::Declined, "Gone"));
    filer.ok(&["content", "update", &empty, "--set-metadata", &declined]);
    let (other, _) = filer.matched(None, &[&drafted("Theirs")]);
    filer.filed_by_hand(&other, "Theirs");
    let origin = filer.opened(None, BRIEF, &[]);
    filer.event(&origin, DROP);
    let chained = format!(
        "{BRIEF}\n\n{}\n{}",
        drafts::source_check::redraft_line(&origin),
        drafts::source_check::from_line(&origin)
    );
    let (no_item, carried) = filer.matched(None, &[&waiting("No item", &empty)]);
    let untitled = format!("{other} \"Missing\"");
    let (no_title, _) = filer.matched(None, &[&waiting("No title", &untitled)]);
    let own = filer.opened(None, &chained, &[&waiting("Own chain", &origin)]);
    filer.judge(&own);
    filer.finish(&own);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    for (request, reference, why) in [
        (&no_item, empty.as_str(), "came to no item"),
        (&no_title, untitled.as_str(), "no filed draft titled \"Missing\""),
        (&own, origin.as_str(), "own chain"),
    ] {
        held_line(&f, request, &[reference, "can never resolve", why, "bead.sh decline-draft"]);
    }
    assert_eq!(filer.items().len(), 1, "only the hand filing");
}

#[test_id(tbwatdk)]
#[test]
fn requests_whose_references_lead_back_to_each_other_each_name_the_loop() {
    let filer = Filer::new("skuld-drafts-loop");
    let (a, carried) = filer.matched(Some(A_ISSUE), &[&waiting("Mine", B_ISSUE)]);
    let (b, _) = filer.matched(Some(B_ISSUE), &[&waiting("Theirs", A_ISSUE)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    for (request, reference) in [(&a, B_ISSUE), (&b, A_ISSUE)] {
        held_line(&f, request, &[reference, "lead back to each other", &a, &b, "bead.sh decline-draft"]);
    }
    assert!(filer.items().is_empty());
}

#[test_id(tdpp8z8)]
#[test]
fn a_restart_while_a_draft_waits_loses_nothing() {
    let filer = Filer::new("skuld-drafts-waits-restart");
    let (a, carried) = filer.matched(None, &[&waiting("After", B_ISSUE)]);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    held_line(&f, &a, &["no request for it yet"]);
    f.w.restarted();
    let (b, _) = filer.matched(Some(B_ISSUE), &[&drafted("Theirs")]);
    f.again();
    f.again();
    let item = filer.filed_as(&b, "Theirs");
    assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));
    assert_eq!(filer.items().len(), 2);
}

#[test_id(tjicuo0)]
#[test]
fn a_hand_filing_takes_exactly_the_ids_the_line_resolves_to() {
    let filer = Filer::new("skuld-drafts-by-hand-refs");
    let (b, _) = filer.matched(None, &[&drafted("Theirs")]);
    let (a, _) = filer.matched(None, &[&waiting("After", &b)]);
    let refused = |depends: &[&str]| {
        let script = filer.dir().join("release/spira/bead.sh");
        let out = filer.run(|| {
            let mut c = filer.command(&script);
            c.env("SPIRA_CONCIERGE", "1").args([
                "file", "After", "--for", "builder", "--repo", "demo", "--priority", "1",
                "--drafted-by", &a,
            ]);
            for on in depends {
                c.args(["--depends-on", on]);
            }
            c
        });
        assert_eq!(out.status.code(), Some(2), "{depends:?}");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let early = refused(&[&b]);
    assert!(early.contains(&format!("{b} has not resolved yet")) && early.contains("\"Theirs\""), "{early}");
    let item = filer.filed_by_hand(&b, "Theirs");
    let other = filer.create("Unrelated", "repo:demo,plan,spira", "2");
    filer.ok(&["create-bead", &other, "--repo", "demo", "--ready"]);
    let missing = refused(&[]);
    assert!(missing.contains(&format!("missing [{item}]")), "{missing}");
    let extra = refused(&[&item, &other]);
    assert!(extra.contains(&format!("not named by the line [{other}]")), "{extra}");
    filer.concierge(&[
        "file", "After", "--for", "builder", "--repo", "demo", "--priority", "1", "--drafted-by",
        &a, "--depends-on", &item,
    ]);
    assert_eq!(filer.edges_of(&a, "After"), set(&[&item]));

    let mixed = format!(
        "### Draft: First\n\n## Build\nx\nDepends: none\n\n### Draft: Second\n\n## Build\ny\nDepends: {b} \"Theirs\", draft 1"
    );
    let (c, _) = filer.matched(None, &[&mixed]);
    let second = |ids: &[&str]| {
        let script = filer.dir().join("release/spira/bead.sh");
        filer.run(|| {
            let mut cmd = filer.command(&script);
            cmd.env("SPIRA_CONCIERGE", "1").args([
                "file", "Second", "--for", "builder", "--repo", "demo", "--priority", "1",
                "--drafted-by", &c,
            ]);
            for on in ids {
                cmd.args(["--depends-on", on]);
            }
            cmd
        })
    };
    let unfiled = second(&[&item, &other]);
    let why = String::from_utf8_lossy(&unfiled.stderr).into_owned();
    assert_eq!(unfiled.status.code(), Some(2), "{why}");
    assert!(why.contains("draft 1, which has not been filed"), "{why}");
}

#[test_id(t4tsyak)]
#[test]
fn work_done_refuses_a_reference_it_can_never_follow() {
    let filer = Filer::new("skuld-drafts-done-refs");
    let done = |line: &str| {
        let id = filer.opened(Some("github:o/r#7"), BRIEF, &[&waiting("After", line)]);
        filer.run(|| {
            let mut c = filer.command(&testkit::bin_exe("spira-lc"));
            c.args(["work", &id, "done", "--delivers", "the drafts", "--actor", "skuld"]);
            c
        })
    };
    for (line, why) in [("github:o/r#7", "own issue"), ("sp-absent \"T\"", "no such Skuld request")] {
        let out = done(line);
        let said = [out.stdout, out.stderr].concat();
        let said = String::from_utf8_lossy(&said);
        assert!(!out.status.success() && said.contains(why), "{line}: {said}");
    }
    let out = done("github:o/r#99");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

#[test_id(ta82emo)]
#[test]
fn a_filing_whose_reference_moved_under_it_waits_rather_than_being_refused() {
    let filer = Filer::new("skuld-drafts-moved");
    let (b, _) = filer.matched(None, &[&drafted("Theirs")]);
    let (a, _) = filer.matched(None, &[&waiting("After", &b)]);
    let other = filer.create("Unrelated", "repo:demo,plan,spira", "2");
    filer.ok(&["create-bead", &other, "--repo", "demo", "--ready"]);
    let file = || {
        filer.ok(&[
            "work", "-", "skuld-file", &a, "After", "--depends-on", &other, "--actor",
            drafts::FILER,
        ])
    };
    let waits = drafts::Filing::Waiting.encode();
    assert!(file().contains(&waits), "unresolved");
    filer.filed_by_hand(&b, "Theirs");
    assert!(file().contains(&waits), "resolved to another id");
    assert!(filer.unfiled(&a, "After"));
}
