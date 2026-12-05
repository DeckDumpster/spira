//! The `duties` row, booted the way `main.rs` boots it, on a virtual clock with scripted store
//! changes, over a model of the verbs of `spira-lc` the row reads and writes through.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::changes::ScriptedChanges;
use runtime::engine::StatusBoard;
use runtime::Engine;
use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::wide::{MemSink, Value as Wide};
use runtime::{EffectSpec, MemJournal, NullMarker, StoreChanged};
use serde_json::{json, Value};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::f::duties;
use spira_runtime::watch_topics::Change;
use spira_runtime::watchers::WATCH_PUBLISH;
use spira_runtime::{open_engine, start_tasks};
use spira_store::lc_call::{LcClient, Reply, Transport, REFUSED};

const SETTLE_MS: u64 = 600_000;
const DAY_MS: u64 = 86_400_000;
const START_MS: u64 = 1_000_000;

fn flag<'a>(a: &'a [String], name: &str) -> Option<&'a str> {
    a.iter().position(|x| x == name).and_then(|i| a.get(i + 1)).map(String::as_str)
}

#[derive(Default)]
struct Data {
    duties: BTreeMap<String, Value>,
    lifecycle: BTreeMap<String, String>,
    next: u64,
    /// Every read the row made, as `verb scope`.
    reads: Vec<String>,
    marks: Vec<(String, String)>,
    mails: Vec<String>,
    mail_fails: bool,
    retained: BTreeMap<String, Value>,
    /// Every value ever set on a topic, in order, and every clear as `None`.
    said: Vec<(String, Option<String>)>,
    /// The seconds the model's own deadlines count from.
    now: i64,
}

#[derive(Default)]
struct Model(Mutex<Data>);

impl Model {
    fn data(&self) -> std::sync::MutexGuard<'_, Data> {
        self.0.try_lock().expect("the model is borrowed twice in one expression")
    }

    fn reply(code: i32, out: Value) -> Result<Reply, String> {
        Ok(Reply { code, out: out.to_string(), err: String::new(), read_ended: false })
    }

    fn open(d: &Value) -> bool {
        matches!(d["state"].as_str(), Some("WAITING" | "DUE"))
    }
}

impl Transport for Model {
    fn exchange(&self, argv: &[String], _: Option<&str>, _: Duration) -> Result<Reply, String> {
        let mut m = self.data();
        let verb = argv[0].as_str();
        match verb {
            "list-duties" => {
                let (item, state) = (flag(argv, "--item"), flag(argv, "--state"));
                m.reads.push(format!("list-duties {}", item.unwrap_or("*")));
                let found: Vec<Value> = m.duties.values().filter(|d| item.is_none_or(|i| d["item"] == i) && state.is_none_or(|s| d["state"] == s)).cloned().collect();
                Model::reply(0, json!({ "duties": found, "next": null }))
            }
            "show-duty" => {
                m.reads.push("show-duty".into());
                match m.duties.get(&argv[1]) {
                    Some(d) => Model::reply(0, d.clone()),
                    None => Model::reply(1, Value::Null),
                }
            }
            "show" => {
                m.reads.push(format!("show {}", argv[1]));
                match m.lifecycle.get(&argv[1]) {
                    Some(s) => Model::reply(0, json!({ "bead": { "state": s } })),
                    None => Model::reply(1, Value::Null),
                }
            }
            "duty-deadlines" => {
                m.reads.push("duty-deadlines".into());
                let limit: usize = flag(argv, "--limit").and_then(|l| l.parse().ok()).unwrap_or(100);
                let mut open: Vec<Value> = m.duties.values().filter(|d| Model::open(d) && d["overdue"] == false).cloned().collect();
                open.sort_by_key(|d| (d["deadline"].as_i64(), d["duty_id"].as_str().map(String::from)));
                open.truncate(limit);
                Model::reply(0, json!({ "duties": open }))
            }
            "mark-duty" => {
                let (id, as_) = (argv[1].clone(), flag(argv, "--as").unwrap_or_default().to_string());
                let Some(d) = m.duties.get_mut(&id) else { return Model::reply(1, Value::Null) };
                let moves = match as_.as_str() {
                    "due" => d["state"] == "WAITING",
                    "overdue" => Model::open(d) && d["overdue"] == false,
                    _ => false,
                };
                if !moves {
                    return Ok(Reply { code: REFUSED, out: String::new(), err: format!("refused: {id}"), read_ended: false });
                }
                if as_ == "due" {
                    d["state"] = json!("DUE");
                } else {
                    d["overdue"] = json!(true);
                }
                d["version"] = json!(d["version"].as_u64().unwrap_or(0) + 1);
                let out = d.clone();
                m.marks.push((id, as_));
                Model::reply(0, out)
            }
            other => Err(format!("the model has no verb {other}")),
        }
    }
}

struct Runner(Arc<Model>);

impl EffectRunner for Runner {
    fn run(&self, _: &str, _: &EffectSpec) -> Result<String, String> {
        unreachable!("the driver names the task")
    }

    fn run_for_task(&self, _: &str, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let lc = LcClient::over(self.0.clone(), true);
        match spec.name.as_str() {
            duties::LOOK => duties::look(&lc, &spec.input),
            duties::MARK_DUE => duties::mark_due(&lc, &spec.input),
            duties::MARK_OVERDUE => duties::mark_overdue(&lc, &spec.input),
            duties::MAIL => duties::mail(&spec.input, &|subject, _| {
                let mut m = self.0.data();
                if m.mail_fails {
                    return Err("no mail environment configured".into());
                }
                m.mails.push(subject.to_string());
                Ok("sent".into())
            }),
            WATCH_PUBLISH => {
                let change: Change<Value> = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
                let mut m = self.0.data();
                for (id, v) in change.set {
                    let topic = format!("{}/{id}", change.prefix);
                    m.said.push((topic.clone(), v["state"].as_str().map(String::from)));
                    m.retained.insert(topic, v);
                }
                for id in change.clear {
                    let topic = format!("{}/{id}", change.prefix);
                    m.said.push((topic.clone(), None));
                    m.retained.remove(&topic);
                }
                Ok("{}".into())
            }
            _ => Ok("{}".into()),
        }
    }
}

/// The sweep as the service runs it, so a virtual day is a thousand wakes and not tens of thousands.
const SWEEP_MS: u64 = 60_000;

struct World {
    d: VirtualDriver,
    clock: VirtualClock,
    model: Arc<Model>,
    changes: Arc<ScriptedChanges>,
    board: Arc<StatusBoard>,
    sink: Arc<MemSink>,
    rev: u64,
}

impl World {
    fn boot(journal: Arc<MemJournal>, clock: &VirtualClock, model: Arc<Model>, rev: u64) -> World {
        World::boot_rows(journal, clock, model, rev, false)
    }

    /// `alone` registers only the duties row: a day of its virtual time then costs the wakes it arms, not those of every other row's period.
    fn boot_rows(journal: Arc<MemJournal>, clock: &VirtualClock, model: Arc<Model>, rev: u64, alone: bool) -> World {
        let s = fixture();
        let c: Arc<dyn Clock> = Arc::new(clock.clone());
        let sink = MemSink::new();
        let mut engine = if alone {
            let regs = spira_runtime::registrations(&s).into_iter().filter(|r| r.name == duties::NAME).collect();
            let mut engine = Engine::open(journal, c, regs, 0).unwrap().with_sink(sink.clone()).with_marker(Arc::new(NullMarker)).unwrap();
            let (_, stream, kind) = spira_runtime::tasks::all().zip(spira_runtime::tasks::boots()).find(|(t, _)| t.name == duties::NAME).unwrap().1;
            engine.start(stream, kind);
            engine
        } else {
            let mut engine = open_engine(&s, journal, c, Arc::new(NullMarker), sink.clone(), vec![], Duration::from_secs(10)).unwrap();
            start_tasks(&mut engine);
            engine
        };
        let changes = Arc::new(ScriptedChanges::default());
        changes.set(rev);
        let board = Arc::new(StatusBoard::default());
        let engine = engine.with_sweep(SWEEP_MS, changes.clone()).with_status_board(board.clone());
        let d = VirtualDriver::new(engine, clock.clone(), Arc::new(Runner(model.clone())));
        World { d, clock: clock.clone(), model, changes, board, sink, rev }
    }

    fn fresh() -> World {
        World::fresh_rows(false)
    }

    fn fresh_alone() -> World {
        World::fresh_rows(true)
    }

    fn fresh_rows(alone: bool) -> World {
        let clock = VirtualClock::new(START_MS);
        let model = Arc::new(Model::default());
        model.data().now = (START_MS / 1000) as i64;
        let mut w = World::boot_rows(MemJournal::new(), &clock, model, 1, alone);
        w.run_for(SETTLE_MS);
        w
    }

    fn run_for(&mut self, ms: u64) {
        self.d.run_until(self.clock.now_ms() + ms).unwrap();
    }

    fn now_s(&self) -> i64 {
        (self.clock.now_ms() / 1000) as i64
    }

    fn store_changed(&mut self, keys: &[&str]) {
        self.rev += 1;
        self.changes.set(self.rev);
        self.d.submit(StoreChanged { rev: self.rev, keys: keys.iter().map(|k| k.to_string()).collect(), ..Default::default() }.submit()).unwrap();
        self.run_for(1_000);
    }

    fn set_item(&mut self, item: &str, state: &str) {
        self.model.data().lifecycle.insert(item.into(), state.into());
        self.store_changed(&[&format!("lifecycle/{item}")]);
    }

    /// A duty added and the store's word of it; a deadline `in_s` seconds from now.
    fn add(&mut self, owner: &str, item: Option<&str>, when: Option<&str>, in_s: i64, text: &str) -> String {
        let id = self.insert(owner, item, when, in_s, text);
        self.store_changed(&[&format!("duties/{id}")]);
        id
    }

    /// A duty added with no word of it to the scheduler.
    fn insert(&self, owner: &str, item: Option<&str>, when: Option<&str>, in_s: i64, text: &str) -> String {
        let mut m = self.model.data();
        m.next += 1;
        let id = format!("du-{:08}", m.next);
        let deadline = self.now_s() + in_s;
        m.duties.insert(id.clone(), json!({ "duty_id": id, "owner": owner, "item": item, "condition": when, "deadline": deadline, "text": text, "state": "WAITING", "overdue": false, "version": 0 }));
        id
    }

    fn close(&mut self, id: &str, state: &str) {
        self.model.data().duties.get_mut(id).unwrap()["state"] = json!(state);
        self.store_changed(&[&format!("duties/{id}")]);
    }

    fn runs(&self, ms: u64) -> u64 {
        let f = self.board.firings(ms, self.clock.now_ms());
        f.tasks.get(duties::NAME).map_or(0, |t| t.by_kind.values().sum())
    }

    /// Each wake's `(duties evaluated, pairs)` since the last call.
    fn evaluated(&self) -> Vec<(i64, i64)> {
        let int = |f: &runtime::wide::Fields, k: &str| match f.get(k) {
            Some(Wide::Int(n)) => Some(*n),
            _ => None,
        };
        self.sink.records().iter().filter_map(|f| Some((int(f, "duties.evaluated")?, int(f, "duties.pairs")?))).collect()
    }

    fn state_of(&self, topic: &str) -> Option<String> {
        self.model.data().retained.get(topic).and_then(|v| v["state"].as_str().map(String::from))
    }

    fn said(&self, topic: &str) -> Vec<Option<String>> {
        self.model.data().said.iter().filter(|(t, _)| t == topic).map(|(_, s)| s.clone()).collect()
    }
}

#[test_id(tn52q7x)]
#[test]
fn an_item_state_duty_publishes_once_when_its_item_reaches_the_state_and_nothing_before_or_after() {
    let mut w = World::fresh();
    w.model.data().lifecycle.insert("sp-a".into(), "READY".into());
    let id = w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 7 * 86_400, "compare the cube page with the deck page");
    let topic = format!("duty/concierge/{id}");
    assert_eq!(w.state_of(&topic), None, "a duty whose item is not there waits");

    w.set_item("sp-a", "WORKING");
    assert_eq!(w.said(&topic), Vec::<Option<String>>::new(), "WORKING publishes nothing");

    w.set_item("sp-a", "LANDED");
    assert_eq!(w.said(&topic), [Some("DUE".to_string())]);
    let held = w.model.data().retained[&topic].clone();
    assert_eq!((held["item"].as_str(), held["text"].as_str()), (Some("sp-a"), Some("compare the cube page with the deck page")));
    assert!(held["deadline"].is_i64(), "{held}");

    w.store_changed(&[&format!("duties/{id}")]);
    w.set_item("sp-a", "LANDED");
    w.set_item("sp-a", "DONE");
    assert_eq!(w.said(&topic), [Some("DUE".to_string())], "a further change to the item and the echo of the mark publish nothing more");
    assert_eq!(w.model.data().marks, [(id, "due".to_string())]);
}

#[test_id(thg7j80)]
#[test]
fn a_duty_added_when_its_item_is_already_in_the_named_state_is_due_on_that_add() {
    let mut w = World::fresh();
    w.model.data().lifecycle.insert("sp-a".into(), "LANDED".into());
    w.model.data().reads.clear();
    let id = w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 86_400, "tell him");
    assert_eq!(w.state_of(&format!("duty/concierge/{id}")).as_deref(), Some("DUE"));
    assert_eq!(w.evaluated().last(), Some(&(1, 1)), "that duty alone is evaluated");
    assert_eq!(w.model.data().reads.iter().filter(|r| r.starts_with("list-duties")).count(), 0, "a duty added is read, not the duties of its item");
}

#[test_id(tnkzurg)]
#[test]
fn a_virtual_day_with_open_duties_and_no_change_or_deadline_inside_it_runs_the_row_zero_times() {
    let mut w = World::fresh_alone();
    w.model.data().lifecycle.insert("sp-a".into(), "WORKING".into());
    w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 3 * 86_400, "a");
    w.add("dwarf", None, None, 4 * 86_400, "b");
    w.run_for(10_000);
    let asked = w.model.data().reads.len();
    assert!(asked > 0, "the row reads when it starts and when a duty is added, so its silence below means something");
    w.run_for(DAY_MS);
    assert_eq!(w.runs(DAY_MS), 0, "no run began in the day");
    assert_eq!(w.model.data().reads.len(), asked, "and nothing was read");
}

#[test_id(tvhjhky)]
#[test]
fn a_deadline_passing_marks_a_waiting_and_a_due_duty_overdue_once_each_with_one_mail_each_and_a_deadline_only_duty_is_never_due() {
    let mut w = World::fresh_alone();
    w.model.data().lifecycle.insert("sp-a".into(), "WORKING".into());
    let waiting = w.add("concierge", None, None, 600, "deadline only");
    let due = w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 1_200, "item then deadline");
    w.set_item("sp-a", "LANDED");
    let (t_waiting, t_due) = (format!("duty/concierge/{waiting}"), format!("duty/concierge/{due}"));
    assert_eq!(w.state_of(&t_due).as_deref(), Some("DUE"));
    assert_eq!(w.state_of(&t_waiting), None);

    w.run_for(600_000);
    assert_eq!(w.said(&t_waiting), [Some("OVERDUE".to_string())], "deadline-only goes overdue at its deadline and never DUE");
    assert_eq!(w.model.data().mails.len(), 1);

    w.run_for(600_000 + 60_000);
    assert_eq!(w.said(&t_due), [Some("DUE".to_string()), Some("OVERDUE".to_string())]);
    assert_eq!(w.state_of(&t_due).as_deref(), Some("OVERDUE"));
    let mails = w.model.data().mails.clone();
    let overdue_marks: Vec<String> = w.model.data().marks.iter().filter(|(_, m)| m == "overdue").map(|(i, _)| i.clone()).collect();
    assert_eq!(overdue_marks, [waiting.clone(), due.clone()]);
    assert!(mails.len() == 2 && mails[0].contains(&waiting) && mails[1].contains(&due), "{mails:?}");

    w.run_for(DAY_MS);
    assert_eq!(w.model.data().mails.len(), mails.len(), "no mail is sent twice");
}

#[test_id(tum2vxm)]
#[test]
fn done_and_withdraw_clear_the_duty_topic() {
    let mut w = World::fresh();
    w.model.data().lifecycle.insert("sp-a".into(), "LANDED".into());
    let (done, withdrawn) = (w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 86_400, "a"), w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 86_400, "b"));
    let topics = [format!("duty/concierge/{done}"), format!("duty/concierge/{withdrawn}")];
    assert!(topics.iter().all(|t| w.state_of(t).as_deref() == Some("DUE")));
    w.close(&done, "DONE");
    assert_eq!((w.state_of(&topics[0]), w.state_of(&topics[1]).as_deref()), (None, Some("DUE")));
    w.close(&withdrawn, "WITHDRAWN");
    assert_eq!(w.state_of(&topics[1]), None);
}

#[test_id(thq8njy)]
#[test]
fn a_change_wakes_one_evaluation_per_duty_the_moved_item_concerns_and_reads_no_other_duty() {
    let mut w = World::fresh();
    for i in 0..1_000 {
        w.insert("concierge", Some(&format!("sp-{i}")), Some("item-state=LANDED"), 86_400, "x");
    }
    for _ in 0..50 {
        w.insert("concierge", Some("sp-a"), Some("item-state=LANDED"), 86_400, "y");
    }
    w.model.data().lifecycle.insert("sp-a".into(), "WORKING".into());
    w.model.data().reads.clear();
    let before = w.evaluated().len();

    w.store_changed(&["lifecycle/sp-a"]);
    let wakes = w.evaluated();
    assert_eq!(wakes[before..], [(50, 1)], "fifty duties, one pair");
    let reads = w.model.data().reads.clone();
    assert_eq!(reads.iter().filter(|r| r.starts_with("list-duties")).collect::<Vec<_>>(), ["list-duties sp-a"], "{reads:?}");

    w.model.data().reads.clear();
    w.store_changed(&["lifecycle/sp-nobody"]);
    assert_eq!(w.evaluated()[before + 1..], [(0, 0)], "a change to an item no duty names evaluates none");
    assert_eq!(w.model.data().reads, ["list-duties sp-nobody"], "one empty lookup");
}

#[test_id(tgsd02r)]
#[test]
fn a_stop_and_start_makes_a_met_condition_due_once_a_passed_deadline_overdue_once_and_a_deadline_ahead_fire_at_its_time() {
    let clock = VirtualClock::new(START_MS);
    let model = Arc::new(Model::default());
    let journal = MemJournal::new();
    let mut w = World::boot(journal.clone(), &clock, model.clone(), 1);
    w.run_for(SETTLE_MS);
    model.data().lifecycle.insert("sp-a".into(), "WORKING".into());
    let met = w.add("concierge", Some("sp-a"), Some("item-state=LANDED"), 86_400, "condition");
    let passed = w.add("concierge", None, None, 600, "deadline passes while stopped");
    let ahead = w.add("concierge", None, None, 3_000, "deadline ahead");
    let rev = w.rev;
    drop(w);

    model.data().lifecycle.insert("sp-a".into(), "LANDED".into());
    clock.advance_to(clock.now_ms() + 1_200_000);
    let mut w = World::boot(journal, &clock, model.clone(), rev + 1);
    w.run_for(SETTLE_MS);
    assert_eq!(w.state_of(&format!("duty/concierge/{met}")).as_deref(), Some("DUE"));
    assert_eq!(w.state_of(&format!("duty/concierge/{passed}")).as_deref(), Some("OVERDUE"));
    assert_eq!(w.state_of(&format!("duty/concierge/{ahead}")), None, "a deadline still ahead has not fired");
    let marks = w.model.data().marks.clone();
    let once = |id: &str, as_: &str| marks.iter().filter(|(i, a)| i == id && a == as_).count();
    assert_eq!((once(&met, "due"), once(&passed, "overdue")), (1, 1));
    assert_eq!(w.model.data().mails.len(), 1);

    w.run_for(3_600_000);
    assert_eq!(w.state_of(&format!("duty/concierge/{ahead}")).as_deref(), Some("OVERDUE"), "the deadline ahead fires at its time");
    assert_eq!(w.model.data().mails.len(), 2);
    assert_eq!(w.said(&format!("duty/concierge/{met}")), [Some("DUE".to_string())]);
}

#[test_id(tt41lkp)]
#[test]
fn a_refused_overdue_mail_leaves_the_topic_saying_overdue() {
    let mut w = World::fresh();
    w.model.data().mail_fails = true;
    let id = w.add("concierge", None, None, 300, "deadline only");
    w.run_for(360_000);
    assert_eq!(w.state_of(&format!("duty/concierge/{id}")).as_deref(), Some("OVERDUE"));
    assert_eq!(w.model.data().mails, Vec::<String>::new());
}
