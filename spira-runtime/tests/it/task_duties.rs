//! The `duties` row, booted the way `main.rs` boots it, on a virtual clock with scripted store
//! changes, over a model of the verbs of `spira-lc` the row reads and writes through.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use runtime::changes::ScriptedChanges;
use runtime::engine::StatusBoard;
use runtime::host::{EffectRunner, VirtualDriver};
use runtime::ports::{Clock, VirtualClock};
use runtime::wide::{MemSink, Value as Wide};
use runtime::Engine;
use runtime::{EffectSpec, FileChanged, MemJournal, NullMarker, StoreChanged};
use serde_json::{json, Value};
use spira_runtime::settings::fixture;
use spira_runtime::tasks::f::duties::{self, Active, Releases};
use spira_runtime::watch_topics::Change;
use spira_runtime::watchers::WATCH_PUBLISH;
use spira_runtime::{open_engine, start_tasks};
use spira_store::lc_call::{LcClient, Reply, Transport, REFUSED};

const SETTLE_MS: u64 = 600_000;
const DAY_MS: u64 = 86_400_000;
const START_MS: u64 = 1_000_000;

fn flag<'a>(a: &'a [String], name: &str) -> Option<&'a str> {
    a.iter()
        .position(|x| x == name)
        .and_then(|i| a.get(i + 1))
        .map(String::as_str)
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
    mail_bodies: Vec<String>,
    mail_fails: bool,
    retained: BTreeMap<String, Value>,
    /// Every value ever set on a topic, in order, and every clear as `None`.
    said: Vec<(String, Option<String>)>,
    /// The seconds the model's own deadlines count from.
    now: i64,
    /// Every lookup by condition, as the spec asked for.
    cond_reads: Vec<String>,
    /// Each round as `(repo, state)`, by batch id.
    batches: BTreeMap<String, (String, String)>,
    /// The release the `current` link names.
    active: Option<(String, String)>,
    /// The items the commits of each release commit name.
    carried: BTreeMap<String, BTreeSet<String>>,
    /// Each release commit whose commits were read.
    commit_reads: Vec<String>,
    /// The items named only by commits older than the window of each release commit.
    deep: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Default)]
struct Model(Mutex<Data>);

impl Model {
    fn data(&self) -> std::sync::MutexGuard<'_, Data> {
        self.0
            .try_lock()
            .expect("the model is borrowed twice in one expression")
    }

    fn reply(code: i32, out: Value) -> Result<Reply, String> {
        Ok(Reply {
            code,
            out: out.to_string(),
            err: String::new(),
            read_ended: false,
        })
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
            "list" if argv.iter().any(|a| a == "--batches") => {
                let ended = |s: &str| matches!(s, "LANDED" | "SETTLED" | "ABANDONED" | "DISCARDED");
                let windowed = flag(argv, "--window").is_some();
                let newest: Vec<(&String, &(String, String))> =
                    m.batches.iter().rev().take(8).collect();
                let rows: Vec<Value> = m
                    .batches
                    .iter()
                    .filter(|(id, (_, state))| if windowed { !ended(state) } else { newest.iter().any(|(n, _)| n == id) })
                    .map(|(id, (repo, state))| json!({ "batch_id": id, "repo": repo, "state": state }))
                    .collect();
                Model::reply(0, Value::Array(rows))
            }
            "list" => {
                let rows: Vec<Value> = m
                    .lifecycle
                    .iter()
                    .filter(|(_, s)| flag(argv, "--state").is_none_or(|w| *s == w))
                    .map(|(id, s)| json!({ "bead_id": id, "state": s }))
                    .take(1)
                    .collect();
                Model::reply(0, Value::Array(rows))
            }
            "list-duties" => {
                let (item, state, cond) = (
                    flag(argv, "--item"),
                    flag(argv, "--state"),
                    flag(argv, "--condition"),
                );
                match cond {
                    Some(c) => m.cond_reads.push(c.to_string()),
                    None => m.reads.push(format!("list-duties {}", item.unwrap_or("*"))),
                }
                let named = |d: &Value, c: &str| {
                    d["condition"]
                        .as_str()
                        .is_some_and(|k| k == c || k.split('=').next() == Some(c))
                };
                let found: Vec<Value> = m
                    .duties
                    .values()
                    .filter(|d| {
                        item.is_none_or(|i| d["item"] == i)
                            && state.is_none_or(|s| d["state"] == s)
                            && cond.is_none_or(|c| named(d, c))
                    })
                    .cloned()
                    .collect();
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
                let limit: usize = flag(argv, "--limit")
                    .and_then(|l| l.parse().ok())
                    .unwrap_or(100);
                let mut open: Vec<Value> = m
                    .duties
                    .values()
                    .filter(|d| Model::open(d) && d["overdue"] == false)
                    .cloned()
                    .collect();
                open.sort_by_key(|d| {
                    (
                        d["deadline"].as_i64(),
                        d["duty_id"].as_str().map(String::from),
                    )
                });
                open.truncate(limit);
                Model::reply(0, json!({ "duties": open }))
            }
            "mark-duty" => {
                let (id, as_) = (
                    argv[1].clone(),
                    flag(argv, "--as").unwrap_or_default().to_string(),
                );
                let Some(d) = m.duties.get_mut(&id) else {
                    return Model::reply(1, Value::Null);
                };
                let moves = match as_.as_str() {
                    "due" => d["state"] == "WAITING",
                    "overdue" => Model::open(d) && d["overdue"] == false,
                    _ => false,
                };
                if !moves {
                    return Ok(Reply {
                        code: REFUSED,
                        out: String::new(),
                        err: format!("refused: {id}"),
                        read_ended: false,
                    });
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

struct Scripted(Arc<Model>);

impl Releases for Scripted {
    fn active(&self) -> Option<Active> {
        self.0
            .data()
            .active
            .clone()
            .map(|(name, commit)| Active { name, commit })
    }

    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String> {
        let mut m = self.0.data();
        m.commit_reads.push(commit.to_string());
        Ok(m.carried.get(commit).cloned().unwrap_or_default())
    }

    fn names(&self, commit: &str, item: &str) -> Result<bool, String> {
        let m = self.0.data();
        Ok(m.deep.get(commit).is_some_and(|d| d.contains(item)))
    }
}

impl EffectRunner for Runner {
    fn run(&self, _: &str, _: &EffectSpec) -> Result<String, String> {
        unreachable!("the driver names the task")
    }

    fn run_for_task(&self, _: &str, _: &str, spec: &EffectSpec) -> Result<String, String> {
        let lc = LcClient::over(self.0.clone(), true);
        match spec.name.as_str() {
            duties::LOOK => duties::look(&lc, &spec.input, &Scripted(self.0.clone())),
            duties::MARK_DUE => duties::mark_due(&lc, &spec.input),
            duties::MARK_OVERDUE => duties::mark_overdue(&lc, &spec.input),
            duties::MAIL => duties::mail(&spec.input, &|subject, body| {
                let mut m = self.0.data();
                if m.mail_fails {
                    return Err("no mail environment configured".into());
                }
                m.mails.push(subject.to_string());
                m.mail_bodies.push(body.to_string());
                Ok("sent".into())
            }),
            WATCH_PUBLISH => {
                let change: Change<Value> =
                    serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
                let mut m = self.0.data();
                for (id, v) in change.set {
                    let topic = format!("{}/{id}", change.prefix);
                    m.said
                        .push((topic.clone(), v["state"].as_str().map(String::from)));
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
    fn boot_rows(
        journal: Arc<MemJournal>,
        clock: &VirtualClock,
        model: Arc<Model>,
        rev: u64,
        alone: bool,
    ) -> World {
        let s = fixture();
        let c: Arc<dyn Clock> = Arc::new(clock.clone());
        let sink = MemSink::new();
        let engine = if alone {
            let regs = spira_runtime::registrations(&s)
                .into_iter()
                .filter(|r| r.name == duties::NAME)
                .collect();
            let mut engine = Engine::open(journal, c, regs, 0)
                .unwrap()
                .with_sink(sink.clone())
                .with_marker(Arc::new(NullMarker))
                .unwrap();
            let (_, stream, kind) = spira_runtime::tasks::all()
                .zip(spira_runtime::tasks::boots())
                .find(|(t, _)| t.name == duties::NAME)
                .unwrap()
                .1;
            engine.start(stream, kind);
            engine
        } else {
            let mut engine = open_engine(
                &s,
                journal,
                c,
                Arc::new(NullMarker),
                sink.clone(),
                vec![],
                Duration::from_secs(10),
            )
            .unwrap();
            start_tasks(&mut engine);
            engine
        };
        let changes = Arc::new(ScriptedChanges::default());
        changes.set(rev);
        let board = Arc::new(StatusBoard::default());
        let engine = engine
            .with_sweep(SWEEP_MS, changes.clone())
            .with_status_board(board.clone());
        let d = VirtualDriver::new(engine, clock.clone(), Arc::new(Runner(model.clone())));
        World {
            d,
            clock: clock.clone(),
            model,
            changes,
            board,
            sink,
            rev,
        }
    }

    fn fresh() -> World {
        World::fresh_rows(false)
    }

    fn fresh_alone() -> World {
        World::fresh_rows(true)
    }

    fn fresh_rows(alone: bool) -> World {
        World::fresh_at(START_MS, alone)
    }

    fn fresh_at(start_ms: u64, alone: bool) -> World {
        let clock = VirtualClock::new(start_ms);
        let model = Arc::new(Model::default());
        model.data().now = (start_ms / 1000) as i64;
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
        self.d
            .submit(
                StoreChanged {
                    rev: self.rev,
                    keys: keys.iter().map(|k| k.to_string()).collect(),
                    ..Default::default()
                }
                .submit(),
            )
            .unwrap();
        self.run_for(1_000);
    }

    fn set_batch(&mut self, repo: &str, id: &str, state: &str) {
        self.model
            .data()
            .batches
            .insert(id.into(), (repo.into(), state.into()));
        self.store_changed(&[&format!("batches/{repo}/{id}")]);
    }

    /// The `current` link moved to release `name` at `commit`, which carries `items`; the file watch says so.
    fn activate(&mut self, name: &str, commit: &str, items: &[&str]) {
        {
            let mut m = self.model.data();
            m.active = Some((name.into(), commit.into()));
            m.carried
                .insert(commit.into(), items.iter().map(|i| i.to_string()).collect());
        }
        self.rev += 1;
        let link = std::path::Path::new(&fixture().task_config["SPIRA_RELEASES"]).join("current");
        self.d
            .submit(
                FileChanged {
                    seq: self.rev,
                    paths: vec![link.to_string_lossy().into_owned()],
                    ..Default::default()
                }
                .submit(),
            )
            .unwrap();
        self.run_for(1_000);
    }

    fn set_item(&mut self, item: &str, state: &str) {
        self.model
            .data()
            .lifecycle
            .insert(item.into(), state.into());
        self.store_changed(&[&format!("lifecycle/{item}")]);
    }

    /// A duty added and the store's word of it; a deadline `in_s` seconds from now.
    fn add(
        &mut self,
        owner: &str,
        item: Option<&str>,
        when: Option<&str>,
        in_s: i64,
        text: &str,
    ) -> String {
        let id = self.insert(owner, item, when, in_s, text);
        self.store_changed(&[&format!("duties/{id}")]);
        id
    }

    /// A duty added with no word of it to the scheduler.
    fn insert(
        &self,
        owner: &str,
        item: Option<&str>,
        when: Option<&str>,
        in_s: i64,
        text: &str,
    ) -> String {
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
        f.tasks
            .get(duties::NAME)
            .map_or(0, |t| t.by_kind.values().sum())
    }

    /// Each wake's `(duties evaluated, pairs)` since the last call.
    fn evaluated(&self) -> Vec<(i64, i64)> {
        let int = |f: &runtime::wide::Fields, k: &str| match f.get(k) {
            Some(Wide::Int(n)) => Some(*n),
            _ => None,
        };
        self.sink
            .records()
            .iter()
            .filter_map(|f| Some((int(f, "duties.evaluated")?, int(f, "duties.pairs")?)))
            .collect()
    }

    fn state_of(&self, topic: &str) -> Option<String> {
        self.model
            .data()
            .retained
            .get(topic)
            .and_then(|v| v["state"].as_str().map(String::from))
    }

    fn said(&self, topic: &str) -> Vec<Option<String>> {
        self.model
            .data()
            .said
            .iter()
            .filter(|(t, _)| t == topic)
            .map(|(_, s)| s.clone())
            .collect()
    }
}

#[test_id(tn52q7x)]
#[test]
fn an_item_state_duty_publishes_once_when_its_item_reaches_the_state_and_nothing_before_or_after() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "READY".into());
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        7 * 86_400,
        "compare the cube page with the deck page",
    );
    let topic = format!("duty/concierge/{id}");
    assert_eq!(
        w.state_of(&topic),
        None,
        "a duty whose item is not there waits"
    );

    w.set_item("sp-a", "WORKING");
    assert_eq!(
        w.said(&topic),
        Vec::<Option<String>>::new(),
        "WORKING publishes nothing"
    );

    w.set_item("sp-a", "LANDED");
    assert_eq!(w.said(&topic), [Some("DUE".to_string())]);
    let held = w.model.data().retained[&topic].clone();
    assert_eq!(
        (held["item"].as_str(), held["text"].as_str()),
        (
            Some("sp-a"),
            Some("compare the cube page with the deck page")
        )
    );
    assert!(held["deadline"].is_i64(), "{held}");

    w.store_changed(&[&format!("duties/{id}")]);
    w.set_item("sp-a", "LANDED");
    w.set_item("sp-a", "DONE");
    assert_eq!(
        w.said(&topic),
        [Some("DUE".to_string())],
        "a further change to the item and the echo of the mark publish nothing more"
    );
    assert_eq!(w.model.data().marks, [(id, "due".to_string())]);
}

fn delivered(held: &Value, topic: &str) -> Vec<String> {
    let mut subscriber = spira_sub::core::Core::new(
        Arc::new(VirtualClock::new(0)),
        spira_sub::core::Saved::default(),
        Duration::ZERO,
    );
    subscriber
        .add(
            "duty/concierge/#",
            "",
            false,
            spira_sub::core::Mode::Spending,
        )
        .unwrap();
    subscriber
        .message(
            topic,
            held.to_string().as_bytes(),
            true,
            spira_sub::core::Mode::Spending,
        )
        .lines
}

#[test_id(tskpwgv)]
#[test]
fn a_due_duty_with_an_item_is_delivered_as_the_design_line() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-76newr".into(), "READY".into());
    let id = w.add(
        "concierge",
        Some("sp-76newr"),
        Some("item-state=LANDED"),
        7 * 86_400,
        "compare the cube page with the deck page before saying deployed",
    );
    w.set_item("sp-76newr", "LANDED");
    let topic = format!("duty/concierge/{id}");
    let held = w.model.data().retained[&topic].clone();
    let at = strand::timefmt::utc_stamp(held["deadline"].as_i64().unwrap());
    assert_eq!(delivered(&held, &topic), [format!("[sub:s1] {topic} DUE item=sp-76newr deadline={at} — compare the cube page with the deck page before saying deployed")]);
}

#[test_id(tf57aha)]
#[test]
fn an_overdue_duty_without_an_item_is_delivered_without_item_and_a_moved_deadline_is_a_new_line() {
    let mut w = World::fresh_alone();
    let id = w.add("concierge", None, None, 600, "deadline only");
    w.run_for(600_000);
    let topic = format!("duty/concierge/{id}");
    let held = w.model.data().retained[&topic].clone();
    let at = strand::timefmt::utc_stamp(held["deadline"].as_i64().unwrap());
    assert_eq!(
        delivered(&held, &topic),
        [format!(
            "[sub:s1] {topic} OVERDUE deadline={at} — deadline only"
        )]
    );

    let mut later = held.clone();
    later["deadline"] = json!(held["deadline"].as_i64().unwrap() + 3600);
    let mut subscriber = spira_sub::core::Core::new(
        Arc::new(VirtualClock::new(0)),
        spira_sub::core::Saved::default(),
        Duration::ZERO,
    );
    subscriber
        .add(
            "duty/concierge/#",
            "",
            false,
            spira_sub::core::Mode::Spending,
        )
        .unwrap();
    for v in [&held, &later] {
        let out = subscriber.message(
            &topic,
            v.to_string().as_bytes(),
            true,
            spira_sub::core::Mode::Spending,
        );
        assert_eq!(out.lines.len(), 1, "{v}");
    }
}

#[test_id(thg7j80)]
#[test]
fn a_duty_added_when_its_item_is_already_in_the_named_state_is_due_on_that_add() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "LANDED".into());
    w.model.data().reads.clear();
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        86_400,
        "tell him",
    );
    assert_eq!(
        w.state_of(&format!("duty/concierge/{id}")).as_deref(),
        Some("DUE")
    );
    assert_eq!(
        w.evaluated().last(),
        Some(&(1, 1)),
        "that duty alone is evaluated"
    );
    assert_eq!(
        w.model
            .data()
            .reads
            .iter()
            .filter(|r| r.starts_with("list-duties"))
            .count(),
        0,
        "a duty added is read, not the duties of its item"
    );
}

#[test_id(tnkzurg)]
#[test]
fn a_virtual_day_with_open_duties_and_no_change_or_deadline_inside_it_runs_the_row_zero_times() {
    let mut w = World::fresh_alone();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "WORKING".into());
    w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        3 * 86_400,
        "a",
    );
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
fn a_deadline_passing_marks_a_waiting_and_a_due_duty_overdue_once_each_with_one_mail_each_and_a_deadline_only_duty_is_never_due(
) {
    let mut w = World::fresh_alone();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "WORKING".into());
    let waiting = w.add("concierge", None, None, 600, "deadline only");
    let due = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        1_200,
        "item then deadline",
    );
    w.set_item("sp-a", "LANDED");
    let (t_waiting, t_due) = (
        format!("duty/concierge/{waiting}"),
        format!("duty/concierge/{due}"),
    );
    assert_eq!(w.state_of(&t_due).as_deref(), Some("DUE"));
    assert_eq!(w.state_of(&t_waiting), None);

    w.run_for(600_000);
    assert_eq!(
        w.said(&t_waiting),
        [Some("OVERDUE".to_string())],
        "deadline-only goes overdue at its deadline and never DUE"
    );
    assert_eq!(w.model.data().mails.len(), 1);

    w.run_for(600_000 + 60_000);
    assert_eq!(
        w.said(&t_due),
        [Some("DUE".to_string()), Some("OVERDUE".to_string())]
    );
    assert_eq!(w.state_of(&t_due).as_deref(), Some("OVERDUE"));
    let mails = w.model.data().mails.clone();
    let overdue_marks: Vec<String> = w
        .model
        .data()
        .marks
        .iter()
        .filter(|(_, m)| m == "overdue")
        .map(|(i, _)| i.clone())
        .collect();
    assert_eq!(overdue_marks, [waiting.clone(), due.clone()]);
    assert!(
        mails.len() == 2 && mails[0].contains(&waiting) && mails[1].contains(&due),
        "{mails:?}"
    );

    w.run_for(DAY_MS);
    assert_eq!(
        w.model.data().mails.len(),
        mails.len(),
        "no mail is sent twice"
    );
}

#[test_id(tum2vxm)]
#[test]
fn done_and_withdraw_clear_the_duty_topic() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "LANDED".into());
    let (done, withdrawn) = (
        w.add(
            "concierge",
            Some("sp-a"),
            Some("item-state=LANDED"),
            86_400,
            "a",
        ),
        w.add(
            "concierge",
            Some("sp-a"),
            Some("item-state=LANDED"),
            86_400,
            "b",
        ),
    );
    let topics = [
        format!("duty/concierge/{done}"),
        format!("duty/concierge/{withdrawn}"),
    ];
    assert!(topics
        .iter()
        .all(|t| w.state_of(t).as_deref() == Some("DUE")));
    w.close(&done, "DONE");
    assert_eq!(
        (w.state_of(&topics[0]), w.state_of(&topics[1]).as_deref()),
        (None, Some("DUE"))
    );
    w.close(&withdrawn, "WITHDRAWN");
    assert_eq!(w.state_of(&topics[1]), None);
}

#[test_id(thq8njy)]
#[test]
fn a_change_wakes_one_evaluation_per_duty_the_moved_item_concerns_and_reads_no_other_duty() {
    let mut w = World::fresh();
    for i in 0..1_000 {
        w.insert(
            "concierge",
            Some(&format!("sp-{i}")),
            Some("item-state=LANDED"),
            86_400,
            "x",
        );
    }
    for _ in 0..50 {
        w.insert(
            "concierge",
            Some("sp-a"),
            Some("item-state=LANDED"),
            86_400,
            "y",
        );
    }
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "WORKING".into());
    w.model.data().reads.clear();
    let before = w.evaluated().len();

    w.store_changed(&["lifecycle/sp-a"]);
    let wakes = w.evaluated();
    assert_eq!(wakes[before..], [(50, 1)], "fifty duties, one pair");
    let reads = w.model.data().reads.clone();
    assert_eq!(
        reads
            .iter()
            .filter(|r| r.starts_with("list-duties"))
            .collect::<Vec<_>>(),
        ["list-duties sp-a"],
        "{reads:?}"
    );

    w.model.data().reads.clear();
    w.store_changed(&["lifecycle/sp-nobody"]);
    assert_eq!(
        w.evaluated()[before + 1..],
        [(0, 0)],
        "a change to an item no duty names evaluates none"
    );
    assert_eq!(
        w.model.data().reads,
        ["list-duties sp-nobody"],
        "one empty lookup"
    );
}

#[test_id(tgsd02r)]
#[test]
fn a_stop_and_start_makes_a_met_condition_due_once_a_passed_deadline_overdue_once_and_a_deadline_ahead_fire_at_its_time(
) {
    let clock = VirtualClock::new(START_MS);
    let model = Arc::new(Model::default());
    let journal = MemJournal::new();
    let mut w = World::boot(journal.clone(), &clock, model.clone(), 1);
    w.run_for(SETTLE_MS);
    model
        .data()
        .lifecycle
        .insert("sp-a".into(), "WORKING".into());
    let met = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        86_400,
        "condition",
    );
    let passed = w.add(
        "concierge",
        None,
        None,
        600,
        "deadline passes while stopped",
    );
    let ahead = w.add("concierge", None, None, 3_000, "deadline ahead");
    let rev = w.rev;
    drop(w);

    model
        .data()
        .lifecycle
        .insert("sp-a".into(), "LANDED".into());
    clock.advance_to(clock.now_ms() + 1_200_000);
    let mut w = World::boot(journal, &clock, model.clone(), rev + 1);
    w.run_for(SETTLE_MS);
    assert_eq!(
        w.state_of(&format!("duty/concierge/{met}")).as_deref(),
        Some("DUE")
    );
    assert_eq!(
        w.state_of(&format!("duty/concierge/{passed}")).as_deref(),
        Some("OVERDUE")
    );
    assert_eq!(
        w.state_of(&format!("duty/concierge/{ahead}")),
        None,
        "a deadline still ahead has not fired"
    );
    let marks = w.model.data().marks.clone();
    let once = |id: &str, as_: &str| marks.iter().filter(|(i, a)| i == id && a == as_).count();
    assert_eq!((once(&met, "due"), once(&passed, "overdue")), (1, 1));
    assert_eq!(w.model.data().mails.len(), 1);

    w.run_for(3_600_000);
    assert_eq!(
        w.state_of(&format!("duty/concierge/{ahead}")).as_deref(),
        Some("OVERDUE"),
        "the deadline ahead fires at its time"
    );
    assert_eq!(w.model.data().mails.len(), 2);
    assert_eq!(
        w.said(&format!("duty/concierge/{met}")),
        [Some("DUE".to_string())]
    );
}

#[test_id(t5os2n1)]
#[test]
fn the_overdue_mail_gives_the_deadline_as_the_instant_duty_list_prints() {
    let mut w = World::fresh_at(1_796_476_000_000, false);
    let in_s = 1_796_477_400 - w.now_s();
    w.add("concierge", None, None, in_s, "deadline only");
    w.run_for((in_s as u64 + 60) * 1000);
    let bodies = w.model.data().mail_bodies.clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains("2026-12-05T13:30:00Z"), "{}", bodies[0]);
    assert!(
        !bodies[0].contains("epoch") && !bodies[0].contains("1796477400"),
        "{}",
        bodies[0]
    );
}

#[test_id(tt41lkp)]
#[test]
fn a_refused_overdue_mail_leaves_the_topic_saying_overdue() {
    let mut w = World::fresh();
    w.model.data().mail_fails = true;
    let id = w.add("concierge", None, None, 300, "deadline only");
    w.run_for(360_000);
    assert_eq!(
        w.state_of(&format!("duty/concierge/{id}")).as_deref(),
        Some("OVERDUE")
    );
    assert_eq!(w.model.data().mails, Vec::<String>::new());
}

fn topic(id: &str) -> String {
    format!("duty/concierge/{id}")
}

#[test_id(tfuj0k8)]
#[test]
fn a_round_finished_duty_is_due_once_when_the_last_open_round_of_its_repo_ends_and_no_other_repo_moves_it(
) {
    let mut w = World::fresh();
    w.model
        .data()
        .batches
        .insert("b-1".into(), ("spira".into(), "CI_RUNNING".into()));
    let id = w.add(
        "concierge",
        None,
        Some("round-finished=spira"),
        86_400,
        "tell him the round ended",
    );
    assert_eq!(
        w.said(&topic(&id)),
        Vec::<Option<String>>::new(),
        "a round is open"
    );

    w.set_batch("spira", "b-1", "GREEN");
    assert_eq!(
        w.said(&topic(&id)),
        Vec::<Option<String>>::new(),
        "GREEN is still open"
    );
    w.set_batch("harness", "b-2", "LANDED");
    w.set_batch("harness", "b-3", "OPEN");
    assert_eq!(
        w.said(&topic(&id)),
        Vec::<Option<String>>::new(),
        "another repository's rounds change nothing"
    );

    w.set_batch("spira", "b-1", "LANDED");
    assert_eq!(w.said(&topic(&id)), [Some("DUE".to_string())]);
    w.set_batch("spira", "b-4", "OPEN");
    w.set_batch("spira", "b-4", "LANDED");
    assert_eq!(w.said(&topic(&id)), [Some("DUE".to_string())], "once");
    assert_eq!(w.model.data().marks, [(id, "due".to_string())]);
}

#[test_id(t4x5gsm)]
#[test]
fn a_round_finished_duty_added_when_no_round_of_its_repo_is_open_is_due_at_once() {
    let mut w = World::fresh();
    w.model
        .data()
        .batches
        .insert("b-1".into(), ("spira".into(), "SETTLED".into()));
    w.model
        .data()
        .batches
        .insert("b-2".into(), ("harness".into(), "OPEN".into()));
    let id = w.add(
        "concierge",
        None,
        Some("round-finished=spira"),
        86_400,
        "now",
    );
    assert_eq!(w.state_of(&topic(&id)).as_deref(), Some("DUE"));
}

#[test_id(txcr8zb)]
#[test]
fn a_fleet_idle_duty_waits_for_the_last_working_item_and_the_last_open_round_and_is_due_once() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "WORKING".into());
    let busy = w.add(
        "concierge",
        None,
        Some("fleet-idle"),
        86_400,
        "while a session works",
    );
    assert_eq!(w.said(&topic(&busy)), Vec::<Option<String>>::new());
    w.set_item("sp-a", "SUBMITTED");
    assert_eq!(w.said(&topic(&busy)), [Some("DUE".to_string())]);
    w.set_item("sp-a", "WORKING");
    w.set_item("sp-a", "SUBMITTED");
    assert_eq!(w.said(&topic(&busy)), [Some("DUE".to_string())], "once");

    w.model
        .data()
        .batches
        .insert("b-1".into(), ("spira".into(), "REBUILDING".into()));
    let round = w.add(
        "concierge",
        None,
        Some("fleet-idle"),
        86_400,
        "while a round runs",
    );
    assert_eq!(
        w.said(&topic(&round)),
        Vec::<Option<String>>::new(),
        "a round is open with no item WORKING"
    );
    w.set_batch("spira", "b-1", "GREEN");
    assert_eq!(
        w.said(&topic(&round)),
        Vec::<Option<String>>::new(),
        "a second state change that leaves a round open"
    );
    w.set_batch("spira", "b-1", "ABANDONED");
    assert_eq!(w.said(&topic(&round)), [Some("DUE".to_string())]);
}

#[test_id(tnbg991)]
#[test]
fn a_release_active_duty_is_due_once_when_the_link_moves_to_the_named_release_and_not_when_it_moves_elsewhere(
) {
    let mut w = World::fresh();
    let id = w.add(
        "concierge",
        None,
        Some("release-active=cafe01"),
        86_400,
        "after the release",
    );
    w.activate("rel-1", "aaaa00", &[]);
    assert_eq!(
        w.said(&topic(&id)),
        Vec::<Option<String>>::new(),
        "another release"
    );
    w.activate("rel-2", "cafe01", &[]);
    assert_eq!(w.said(&topic(&id)), [Some("DUE".to_string())]);
    w.activate("rel-1", "aaaa00", &[]);
    w.activate("rel-2", "cafe01", &[]);
    assert_eq!(w.said(&topic(&id)), [Some("DUE".to_string())], "once");
}

#[test_id(tgrqzlc)]
#[test]
fn an_item_live_duty_is_due_once_when_an_activated_release_carries_its_item_and_a_rollback_does_not_repeat_it(
) {
    let mut w = World::fresh();
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-live"),
        86_400,
        "tell him it is live",
    );
    w.activate("rel-1", "c1", &["sp-b"]);
    assert_eq!(
        w.said(&topic(&id)),
        Vec::<Option<String>>::new(),
        "a release that does not carry sp-a"
    );
    w.activate("rel-2", "c2", &["sp-a", "sp-b"]);
    assert_eq!(w.said(&topic(&id)), [Some("DUE".to_string())]);
    w.activate("rel-1", "c1", &["sp-b"]);
    w.activate("rel-2", "c2", &["sp-a", "sp-b"]);
    assert_eq!(
        w.said(&topic(&id)),
        [Some("DUE".to_string())],
        "a rollback and a return publish nothing more"
    );
}

#[test_id(t3irufm)]
#[test]
fn an_item_live_duty_added_when_the_active_release_already_carries_its_item_is_due_at_once() {
    let mut w = World::fresh();
    w.activate("rel-1", "c1", &["sp-a"]);
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-live"),
        86_400,
        "already live",
    );
    assert_eq!(w.state_of(&topic(&id)).as_deref(), Some("DUE"));
}

#[test_id(tkuvrn4)]
#[test]
fn an_activation_with_five_hundred_item_live_duties_waiting_marks_the_forty_it_carries_and_reads_the_commits_once(
) {
    let mut w = World::fresh();
    for i in 0..500 {
        w.insert(
            "concierge",
            Some(&format!("sp-{i}")),
            Some("item-live"),
            86_400,
            "x",
        );
    }
    w.activate("rel-1", "c1", &[]);
    let (marks, reads) = {
        let m = w.model.data();
        (m.marks.len(), m.commit_reads.len())
    };
    let carried: Vec<String> = (0..40).map(|i| format!("sp-{}", i * 12)).collect();
    let refs: Vec<&str> = carried.iter().map(String::as_str).collect();
    w.activate("rel-2", "c2", &refs);
    let (made_due, read) = {
        let m = w.model.data();
        (m.marks.len() - marks, m.commit_reads.len() - reads)
    };
    assert_eq!(
        (made_due, read),
        (40, 1),
        "forty duties made DUE, the release's commits read once"
    );
    assert_eq!(
        w.evaluated().last().map(|e| e.0),
        Some(500),
        "each waiting duty is checked against the one set"
    );
}

#[test_id(tywc3mh)]
#[test]
fn a_wake_with_no_duty_waiting_on_the_moved_fact_is_one_empty_lookup_per_fact_and_reads_no_release()
{
    let mut w = World::fresh();
    w.model.data().cond_reads.clear();
    w.set_batch("spira", "b-1", "OPEN");
    assert_eq!(
        w.model.data().cond_reads,
        ["round-finished=spira", "fleet-idle"]
    );
    w.model.data().cond_reads.clear();
    w.activate("rel-1", "c1", &["sp-a"]);
    assert_eq!(w.model.data().cond_reads, ["release-active", "item-live"]);
    assert_eq!(
        w.model.data().commit_reads,
        Vec::<String>::new(),
        "no duty waits on a release's items"
    );
    assert_eq!(w.evaluated().last(), Some(&(0, 0)));
}

#[test_id(tk2xmqs)]
#[test]
fn a_round_open_beyond_the_newest_eight_still_holds_round_finished_waiting() {
    let mut w = World::fresh();
    w.model
        .data()
        .batches
        .insert("b-00".into(), ("spira".into(), "CI_RUNNING".into()));
    for i in 1..=12 {
        w.model
            .data()
            .batches
            .insert(format!("b-{i:02}"), ("harness".into(), "LANDED".into()));
    }
    let id = w.add(
        "concierge",
        None,
        Some("round-finished=spira"),
        86_400,
        "old round",
    );
    assert_eq!(
        w.said(&topic(&id)),
        Vec::<Option<String>>::new(),
        "the oldest round is still open"
    );
    w.set_batch("spira", "b-00", "LANDED");
    assert_eq!(w.said(&topic(&id)), [Some("DUE".to_string())]);
}

#[test_id(tpf327u)]
#[test]
fn an_item_live_duty_added_for_an_item_older_than_the_window_is_due_at_once_but_a_waiting_one_is_not_searched_for_on_each_activation(
) {
    let mut w = World::fresh();
    w.model
        .data()
        .deep
        .insert("c1".into(), BTreeSet::from(["sp-old".to_string()]));
    w.activate("rel-1", "c1", &[]);
    let id = w.add(
        "concierge",
        Some("sp-old"),
        Some("item-live"),
        86_400,
        "landed long ago",
    );
    assert_eq!(w.state_of(&topic(&id)).as_deref(), Some("DUE"));
    let waiting = w.insert(
        "concierge",
        Some("sp-other"),
        Some("item-live"),
        86_400,
        "never landed",
    );
    w.activate("rel-2", "c2", &[]);
    assert_eq!(w.said(&topic(&waiting)), Vec::<Option<String>>::new());
}

#[test_id(txavkpe)]
#[test]
fn the_disk_reads_the_current_link_and_the_items_the_commits_of_its_release_name() {
    let tree = testkit::TempDir::new("duties-disk");
    let (repo, releases) = (tree.path().join("repo"), tree.path().join("releases"));
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "main"]);
    git(&[
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "spira: land sp-aaaaaa — first",
    ]);
    git(&[
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "spira: land sp-bbbbbb — second",
    ]);
    let (old, tip) = (git(&["rev-parse", "HEAD~1"]), git(&["rev-parse", "HEAD"]));
    std::fs::create_dir_all(releases.join("rel-9")).unwrap();
    std::fs::write(releases.join("rel-9/MANIFEST"), format!("commit {tip}\n")).unwrap();
    let disk = duties::Disk {
        releases: releases.clone(),
        repo: repo.clone(),
    };
    assert_eq!(disk.active(), None, "no link is no active release");
    std::os::unix::fs::symlink("rel-9", releases.join("current")).unwrap();
    assert_eq!(
        disk.active(),
        Some(Active {
            name: "rel-9".into(),
            commit: tip.clone()
        })
    );
    let items = disk.items(&tip).unwrap();
    assert!(
        items.contains("sp-aaaaaa") && items.contains("sp-bbbbbb"),
        "{items:?}"
    );
    assert!(
        !disk.items(&old).unwrap().contains("sp-bbbbbb"),
        "a commit past the active one is not carried"
    );
    assert_eq!(
        (disk.names(&tip, "sp-aaaaaa"), disk.names(&old, "sp-bbbbbb")),
        (Ok(true), Ok(false))
    );
}

#[test_id(t533haz)]
#[test]
fn the_row_wakes_on_the_current_link_of_the_releases_root_and_declares_the_key_it_reads() {
    let s = fixture();
    let row = spira_runtime::tasks::all()
        .find(|t| t.name == duties::NAME)
        .unwrap();
    assert_eq!(
        (row.files)(&s),
        [std::path::Path::new(&s.task_config["SPIRA_RELEASES"]).join("current")]
    );
    assert!(row.keys.iter().any(|k| k.contains(&"SPIRA_RELEASES")));
    assert!(row.reads.prefixes().contains(&"batches/"));
}

impl World {
    /// A duty changed in the store as `duty change` does, and the store's word of it.
    fn change(&mut self, id: &str, fields: Value) {
        {
            let mut m = self.model.data();
            let d = m.duties.get_mut(id).unwrap();
            for (k, v) in fields.as_object().unwrap() {
                d[k.as_str()] = v.clone();
            }
            d["version"] = json!(d["version"].as_u64().unwrap_or(0) + 1);
        }
        self.store_changed(&[&format!("duties/{id}")]);
    }

    fn held(&self, topic: &str) -> (Option<String>, Option<String>, Option<i64>) {
        let v = self
            .model
            .data()
            .retained
            .get(topic)
            .cloned()
            .unwrap_or(Value::Null);
        (
            v["state"].as_str().map(String::from),
            v["text"].as_str().map(String::from),
            v["deadline"].as_i64(),
        )
    }
}

#[test_id(tkmsr18)]
#[test]
fn a_changed_due_duty_republishes_its_new_text_and_deadline() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "LANDED".into());
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        3_600,
        "old text",
    );
    let t = topic(&id);
    let ahead = w.now_s() + 7_200;
    w.change(&id, json!({ "text": "new text", "deadline": ahead }));
    assert_eq!(
        w.held(&t),
        (Some("DUE".into()), Some("new text".into()), Some(ahead))
    );
    assert_eq!(w.model.data().marks, [(id, "due".to_string())]);
}

#[test_id(t0g94r7)]
#[test]
fn a_changed_overdue_duty_says_overdue_with_its_new_text_without_a_second_mail_until_its_deadline_moves_ahead(
) {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "LANDED".into());
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        300,
        "old text",
    );
    let t = topic(&id);
    w.run_for(360_000);
    assert_eq!(
        (w.state_of(&t).as_deref(), w.model.data().mails.len()),
        (Some("OVERDUE"), 1)
    );

    w.change(&id, json!({ "text": "new text" }));
    assert_eq!(w.held(&t).0.as_deref(), Some("OVERDUE"));
    assert_eq!(w.held(&t).1.as_deref(), Some("new text"));
    assert_eq!(w.model.data().mails.len(), 1, "a republish sends no mail");

    let ahead = w.now_s() + 7_200;
    w.change(&id, json!({ "deadline": ahead, "overdue": false }));
    assert_eq!(
        w.held(&t),
        (Some("DUE".into()), Some("new text".into()), Some(ahead))
    );
}

#[test_id(tr04rfn)]
#[test]
fn a_changed_waiting_overdue_duty_says_overdue_with_its_new_text() {
    let mut w = World::fresh();
    let id = w.add("concierge", None, None, 300, "old text");
    w.run_for(360_000);
    w.change(&id, json!({ "text": "new text" }));
    assert_eq!(w.held(&topic(&id)).0.as_deref(), Some("OVERDUE"));
    assert_eq!(w.held(&topic(&id)).1.as_deref(), Some("new text"));
    assert_eq!(w.model.data().mails.len(), 1);
    let ahead = w.now_s() + 7_200;
    w.change(&id, json!({ "deadline": ahead, "overdue": false }));
    assert_eq!(
        w.state_of(&topic(&id)),
        None,
        "a deadline moved ahead returns a WAITING duty to no topic"
    );
}

#[test_id(t169gb1)]
#[test]
fn a_due_duty_changed_back_to_waiting_has_no_topic() {
    let mut w = World::fresh();
    w.model
        .data()
        .lifecycle
        .insert("sp-a".into(), "LANDED".into());
    let id = w.add(
        "concierge",
        Some("sp-a"),
        Some("item-state=LANDED"),
        3_600,
        "text",
    );
    assert_eq!(w.state_of(&topic(&id)).as_deref(), Some("DUE"));
    w.change(
        &id,
        json!({ "state": "WAITING", "condition": "item-state=DONE" }),
    );
    assert_eq!(w.state_of(&topic(&id)), None);
}
