//! The review of a submitted tip: its four tools over git objects, its one session per tip, and the
//! record each review leaves. The session, the item note and the OTLP record are faked.

use gate::test_review::git::Git;
use gate::test_review::record::{self, Effects, EndedBy, Ending, Record, State};
use gate::test_review::submit::{run_session, start, Call, Started, CUT};
use gate::test_review::{tools, Deps, ItemInfo, Tree, ARMED_KEY, CUTOFF_KEY, MODEL_KEY};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use testkit::TempDir;

const OLD: &str = "told0001";
const NEW: &str = "tnew0001";

fn attr(id: &str) -> String {
    format!("#[{}({id})]\n#[{}]", "test_id", "test")
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

struct Fixture {
    dir: TempDir,
    tip: String,
}

impl Fixture {
    fn root(&self) -> PathBuf {
        self.dir.path().join("repo")
    }
    fn run(&self) -> PathBuf {
        self.dir.path().join("run")
    }
    fn git(&self) -> Git {
        Git::new(&self.root())
    }
}

/// `main` holds an old test; `spira/sp-x` adds `NEW` and changes `OLD`, and the working tree is
/// left on `main` with `krate/src/lib.rs` edited, so the tip and the tree differ.
fn fixture(tests_change: bool) -> Fixture {
    let dir = TempDir::new("test-review-submit");
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let g = |args: &[&str]| testkit::git(&root, args);
    g(&["init", "-q", "-b", "main"]);
    write(
        &root,
        "krate/Cargo.toml",
        "[package]\nname = \"krate\"\nversion = \"0.1.0\"\n",
    );
    write(
        &root,
        "krate/src/lib.rs",
        "pub mod ports;\npub fn at_main() {}\n\npub struct FakeClock {\n    pub now: u64,\n}\n",
    );
    write(
        &root,
        "krate/src/ports.rs",
        "pub trait Clock {\n    fn now(&self) -> u64;\n}\n",
    );
    write(
        &root,
        "krate/tests/it.rs",
        &format!(
            "{}\nfn old_test() {{\n    assert_eq!(1, 1);\n}}\n",
            attr(OLD)
        ),
    );
    g(&["add", "-A"]);
    g(&["commit", "-q", "-m", "base"]);
    g(&["checkout", "-q", "-b", "spira/sp-x"]);
    write(
        &root,
        "krate/src/lib.rs",
        "pub mod ports;\npub fn at_tip() {}\n\npub struct FakeClock {\n    pub now: u64,\n}\n",
    );
    if tests_change {
        write(
            &root,
            "krate/tests/it.rs",
            &format!(
                "{}\nfn old_test() {{\n    assert_eq!(2, 2);\n}}\n\n{}\nfn new_test() {{\n    let _ = std::time::Instant::now();\n}}\n",
                attr(OLD),
                attr(NEW)
            ),
        );
    }
    g(&["add", "-A"]);
    g(&["commit", "-q", "-m", "sp-x: the change"]);
    let tip = g(&["rev-parse", "HEAD"]).trim().to_string();
    g(&["checkout", "-q", "main"]);
    write(
        &root,
        "krate/src/lib.rs",
        "pub fn in_the_working_tree() {}\n",
    );
    Fixture { dir, tip }
}

#[test_id(tt7vu45)]
#[test]
fn each_tool_answers_from_the_submitted_tip_and_not_the_working_tree() {
    let f = fixture(true);
    let (git, tip) = (f.git(), f.tip.as_str());
    let read = tools::call(
        &git,
        tip,
        tools::READ_FILE,
        &json!({"path": "krate/src/lib.rs"}),
    )
    .unwrap();
    assert!(
        read.contains("at_tip") && !read.contains("in_the_working_tree"),
        "{read}"
    );
    let def = tools::call(
        &git,
        tip,
        tools::FIND_DEFINITION,
        &json!({"name": "at_tip"}),
    )
    .unwrap();
    assert!(
        def.contains("krate/src/lib.rs:2") && def.contains("fn at_tip"),
        "{def}"
    );
    assert!(tools::call(
        &git,
        tip,
        tools::FIND_DEFINITION,
        &json!({"name": "in_the_working_tree"})
    )
    .is_err());
    let ports = tools::call(
        &git,
        tip,
        tools::LIST_PORTS_AND_FAKES,
        &json!({"crate_dir": "krate"}),
    )
    .unwrap();
    assert!(
        ports.contains("trait Clock") && ports.contains("struct FakeClock"),
        "{ports}"
    );
    let found = tools::call(&git, tip, tools::SEARCH_TREE, &json!({"name": "at_tip"})).unwrap();
    assert!(found.contains("krate/src/lib.rs:2:"), "{found}");
    assert!(tools::call(
        &git,
        tip,
        tools::SEARCH_TREE,
        &json!({"name": "in_the_working_tree"})
    )
    .is_err());
}

#[test_id(tkqlm2d)]
#[test]
fn a_path_outside_the_tree_and_a_tool_that_is_not_one_are_refused() {
    let f = fixture(true);
    for path in ["../x", "//x", "-p", ":0:x", ""] {
        assert!(
            tools::call(&f.git(), &f.tip, tools::READ_FILE, &json!({"path": path})).is_err(),
            "{path}"
        );
    }
    assert!(tools::call(&f.git(), &f.tip, "write_file", &json!({})).is_err());
}

#[test_id(tpb0e8s)]
#[test]
fn the_server_lists_exactly_the_four_tools_and_answers_a_call() {
    let f = fixture(true);
    let git = f.git();
    let listed = tools::handle(
        &git,
        &f.tip,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, tools::TOOLS);
    let call = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"read_file","arguments":{"path":"krate/src/ports.rs"}}});
    let got = tools::handle(&git, &f.tip, &call.to_string()).unwrap();
    assert!(got["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("trait Clock"));
    assert!(tools::handle(
        &git,
        &f.tip,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
    )
    .is_none());
}

#[test_id(t2xn91c)]
#[test]
fn the_session_is_launched_with_the_four_tools_and_no_built_in_one() {
    let tree = Tree {
        root: Path::new("r"),
        rev: "abc",
    };
    let argv = gate::test_review::session::argv("m", "p", "gate", &tree);
    let after = |flag: &str| argv[argv.iter().position(|a| a == flag).unwrap() + 1].clone();
    assert_eq!(after("--tools"), "");
    let allowed: Vec<String> = after("--allowedTools")
        .split(',')
        .map(str::to_string)
        .collect();
    let want: Vec<String> = tools::TOOLS
        .iter()
        .map(|t| format!("mcp__testreview__{t}"))
        .collect();
    assert_eq!(allowed, want);
    assert!(argv.contains(&"--strict-mcp-config".to_string()));
}

fn call<'a>(f: &'a Fixture, git: &'a Git, armed: bool) -> Call<'a> {
    Call {
        run: Box::leak(Box::new(f.run())),
        git,
        landing: "main",
        bead: "sp-x",
        tip: &f.tip,
        armed,
        cutoff_secs: 90,
        now: 1000,
    }
}

#[test_id(tbm5d3j)]
#[test]
fn a_review_starts_once_per_tip_when_armed_and_a_test_changed() {
    let f = fixture(true);
    let git = f.git();
    assert_eq!(start(&call(&f, &git, false)), Started::Off);
    assert!(record::read(&f.run(), "sp-x", &f.tip).is_none());
    assert_eq!(start(&call(&f, &git, true)), Started::Started);
    let rec = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    assert_eq!(
        (rec.state, rec.started, rec.deadline()),
        (State::Running, 1000, 1090)
    );
    let marks: Vec<(String, bool)> = rec.tests.iter().map(|t| (t.id.clone(), t.new)).collect();
    assert_eq!(marks.len(), 2);
    assert!(
        marks.contains(&(NEW.to_string(), true)) && marks.contains(&(OLD.to_string(), false)),
        "{marks:?}"
    );
    assert_eq!(start(&call(&f, &git, true)), Started::Already);
}

#[test_id(tw83y0h)]
#[test]
fn a_tip_whose_diff_changes_no_test_starts_no_review() {
    let f = fixture(false);
    let git = f.git();
    assert_eq!(start(&call(&f, &git, true)), Started::NoTests);
    assert!(record::read(&f.run(), "sp-x", &f.tip).is_none());
}

struct Deps_ {
    run: PathBuf,
    answer: Result<String, String>,
    second: Option<Result<String, String>>,
    sessions: Cell<u32>,
    inputs: RefCell<Vec<String>>,
}

impl Deps for Deps_ {
    fn cfg(&self, key: &str) -> Result<String, String> {
        match key {
            MODEL_KEY => Ok("m".into()),
            CUTOFF_KEY => Ok("90".into()),
            ARMED_KEY => Ok("true".into()),
            _ => Err(key.into()),
        }
    }
    fn item(&self, _: &str) -> Result<ItemInfo, String> {
        Ok(ItemInfo {
            state: "SUBMITTED".into(),
            description: "## Acceptance\nx\n".into(),
        })
    }
    fn landing_times(&self) -> Result<BTreeMap<String, u64>, String> {
        Ok(BTreeMap::new())
    }
    fn run_dir(&self) -> Result<PathBuf, String> {
        Ok(self.run.clone())
    }
    fn session(
        &self,
        _: &str,
        _: &str,
        input: &str,
        cutoff: Duration,
        tree: &Tree,
    ) -> Result<String, String> {
        self.inputs.borrow_mut().push(input.to_string());
        self.sessions.set(self.sessions.get() + 1);
        assert_eq!(
            cutoff,
            Duration::from_secs(90),
            "each ask has the whole cutoff"
        );
        assert!(!tree.rev.is_empty());
        match (&self.second, self.sessions.get()) {
            (Some(second), 2) => second.clone(),
            _ => self.answer.clone(),
        }
    }
}

#[derive(Default)]
struct Left {
    notes: RefCell<Vec<(String, String)>>,
    emitted: RefCell<Vec<Record>>,
    told: Cell<u32>,
}

impl Effects for Left {
    fn note(&self, bead: &str, text: &str) -> Result<(), String> {
        self.notes.borrow_mut().push((bead.into(), text.into()));
        Ok(())
    }
    fn emit(&self, rec: &Record) {
        self.emitted.borrow_mut().push(rec.clone());
    }
    fn tell(&self, _: &Record) {
        self.told.set(self.told.get() + 1);
    }
}

fn review(answer: Result<String, String>) -> (Fixture, Left, Record, u32) {
    review_asked(answer, None, &|| 1030)
}

fn review_asked(
    answer: Result<String, String>,
    second: Option<Result<String, String>>,
    now: &dyn Fn() -> u64,
) -> (Fixture, Left, Record, u32) {
    let (f, left, rec, n, _) = review_inputs(answer, second, now);
    (f, left, rec, n)
}

fn review_inputs(
    answer: Result<String, String>,
    second: Option<Result<String, String>>,
    now: &dyn Fn() -> u64,
) -> (Fixture, Left, Record, u32, Vec<String>) {
    let f = fixture(true);
    let git = f.git();
    assert_eq!(start(&call(&f, &git, true)), Started::Started);
    let deps = Deps_ {
        run: f.run(),
        answer,
        second,
        sessions: Cell::new(0),
        inputs: RefCell::new(Vec::new()),
    };
    let left = Left::default();
    run_session(&deps, &left, &git, "main", "sp-x", &f.tip, now).unwrap();
    let rec = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    let n = deps.sessions.get();
    (f, left, rec, n, deps.inputs.into_inner())
}

#[test_id(tnf6c1y)]
#[test]
fn a_send_back_is_recorded_with_its_test_id_once_in_the_item_note_and_in_the_otlp_record() {
    let line = "VERDICT: send-back\n- krate/tests/it.rs:10 — question 3 — reads the real clock where krate has a Clock port\nNOTE: odd".to_string();
    let (_f, left, rec, sessions) = review(Ok(line));
    assert_eq!(sessions, 1);
    assert_eq!(
        (rec.state, rec.verdict.as_str(), rec.ended_by),
        (State::Ended, "send-back", Some(EndedBy::Session))
    );
    assert_eq!(
        (rec.preparations.as_slice(), rec.duration_secs),
        (&[30][..], 0)
    );
    assert_eq!(rec.send_backs.len(), 1);
    let b = &rec.send_backs[0];
    assert_eq!(
        (b.file.as_str(), b.line, b.test_id.as_str(), b.question),
        ("krate/tests/it.rs", 10, NEW, 3)
    );
    let notes = left.notes.borrow();
    assert_eq!(notes.len(), 1);
    assert!(
        notes[0].1.contains("new tnew0001")
            && notes[0].1.contains("changed told0001")
            && notes[0].1.contains("Noticed: odd"),
        "{}",
        notes[0].1
    );
    assert_eq!(left.emitted.borrow().len(), 1);
}

#[test_id(t3q4xwu)]
#[test]
fn each_send_back_of_a_review_enters_the_ledger_and_the_sendbacks_counter_counts_it() {
    let line = "VERDICT: send-back\n- krate/tests/it.rs:10 — question 3 — reads the real clock\n"
        .to_string();
    let (f, _left, rec, _) = review(Ok(line));
    let st = spira_config::test_review_ledger::standing(&f.run());
    assert_eq!(st.send_backs, 1);
    let (_, samples) = spira_otel::metrics::fixture::capture(|sink| {
        gate::test_review::session::push_send_backs(sink, &rec)
    });
    let counted: Vec<_> = samples
        .iter()
        .filter(|s| s.name == "test_review_sendbacks")
        .collect();
    assert_eq!(counted.len(), 1, "{samples:?}");
    assert_eq!(counted[0].value, 1.0);
}

#[test_id(til22cs)]
#[test]
fn a_pass_over_a_tip_with_send_backs_is_kept_on_its_review_record() {
    let line = "VERDICT: send-back\n- krate/tests/it.rs:10 — question 3 — reads the real clock\n"
        .to_string();
    let (f, _left, rec, _) = review(Ok(line));
    assert!(!rec.gate_passed);
    assert!(record::mark_gate_passed(&f.run(), "sp-x", &f.tip));
    assert!(record::read(&f.run(), "sp-x", &f.tip).unwrap().gate_passed);
    assert!(!record::mark_gate_passed(&f.run(), "sp-x", "tnone"));
}

#[test_id(tye8hs7)]
#[test]
fn the_gate_tooling_dashboard_has_a_test_code_reviewer_panel_querying_each_counter_by_name() {
    let dash: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../spira/metrics/grafana/dashboards/gate-tooling.json"
    )))
    .unwrap();
    let panel = dash["panels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["title"] == "Test code reviewer")
        .expect("the panel");
    let exprs: Vec<&str> = panel["targets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["expr"].as_str())
        .collect();
    for counter in [
        "test_review_sendbacks",
        "test_review_refutations",
        "test_review_wrong_sendbacks",
        "test_review_sendbacks_landed",
        "test_review_seconds",
        "test_review_preparing_seconds",
        "test_review_died",
        "test_review_out_of_form",
        "test_review_cut",
    ] {
        assert!(
            exprs.iter().any(|e| e.contains(counter)),
            "{counter}: {exprs:?}"
        );
    }
}

#[test_id(tre7ry1)]
#[test]
fn an_answer_outside_the_form_is_asked_for_once_more_and_the_second_one_counts() {
    let (_f, _left, rec, sessions, inputs) = review_inputs(
        Ok("Looks fine to me".into()),
        Some(Ok("VERDICT: clean".into())),
        &|| 1030,
    );
    assert_eq!((sessions, rec.verdict.as_str()), (2, "clean"));
    assert!(!inputs[0].contains(gate::test_review::verdict::FORM));
    assert!(inputs[1].starts_with(&inputs[0]));
    assert!(inputs[1].contains(gate::test_review::verdict::FORM));
}

#[test_id(tdie1ss)]
#[test]
fn a_session_that_fails_is_a_death_not_an_ask_and_the_review_begins_again_until_the_third() {
    let (f, left, rec, sessions) = review(Err("the session failed (exit 1)".into()));
    assert_eq!(
        (sessions, rec.ended_by, rec.sessions),
        (1, Some(EndedBy::Died), 1)
    );
    let git = f.git();
    for n in 2..=3u32 {
        assert_eq!(
            admission_of(&f, &git, false),
            gate::test_review::admit::Admission::Begin
        );
        let again = Call {
            now: 2000,
            ..call(&f, &git, true)
        };
        assert_eq!(start(&again), Started::Started);
        let r = record::read(&f.run(), "sp-x", &f.tip).unwrap();
        assert_eq!((r.state, r.sessions), (State::Running, n));
        assert_eq!(start(&again), Started::Already);
        let none = gate::test_review::verdict::Verdict::None("gone".into());
        let end = Ending {
            verdict: &none,
            by: EndedBy::Died,
            now: 2010,
        };
        assert!(record::finish(
            &f.run(),
            &left,
            "sp-x",
            &f.tip,
            &end,
            &|_, _| None
        ));
    }
    let gate::test_review::admit::Admission::Return(text) = admission_of(&f, &git, false) else {
        panic!("the third death returns the item")
    };
    assert!(
        text.starts_with(gate::test_review::admit::NO_VERDICT),
        "{text}"
    );
    assert_eq!(left.told.get(), 1);
}

#[test_id(tdie2st)]
#[test]
fn a_running_record_past_its_cutoff_and_grace_is_ended_as_died_by_whoever_reads_it() {
    use gate::test_review::admit::Admission;
    let f = fixture(true);
    let git = f.git();
    assert_eq!(start(&call(&f, &git, true)), Started::Started);
    let at = |now| {
        let left = Left::default();
        let a = gate::test_review::admit::admission(&gate::test_review::admit::Ask {
            run: &f.run(),
            git: &git,
            landing: "main",
            bead: "sp-x",
            tip: &f.tip,
            armed: true,
            refuting: false,
            now,
            fx: &left,
        });
        let n = left.emitted.borrow().len();
        (a, n)
    };
    assert_eq!(
        at(1000 + 90 + 60),
        (Admission::Wait("its test review is running".into()), 0)
    );
    let mut asking = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    asking.begin_ask(1100);
    record::write(&f.run(), &asking).unwrap();
    assert_eq!(
        at(1100 + 90 + 60),
        (Admission::Wait("its test review is running".into()), 0)
    );
    assert_eq!(at(1100 + 90 + 61), (Admission::Begin, 1));
    let mut third = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    third.sessions = 3;
    third.state = State::Running;
    third.ended_by = None;
    record::write(&f.run(), &third).unwrap();
    let left = Left::default();
    let a = gate::test_review::admit::admission(&gate::test_review::admit::Ask {
        run: &f.run(),
        git: &git,
        landing: "main",
        bead: "sp-x",
        tip: &f.tip,
        armed: true,
        refuting: false,
        now: 5000,
        fx: &left,
    });
    assert!(matches!(a, Admission::Return(_)), "{a:?}");
    assert_eq!(left.told.get(), 1);
    let rec = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    assert_eq!(rec.ended_by, Some(EndedBy::Died));
}

#[test_id(tre7ry2)]
#[test]
fn two_answers_outside_the_form_end_the_review_with_no_verdict_after_two_asks_and_no_more() {
    let (_f, _left, rec, sessions) = review(Ok("Looks fine to me".into()));
    assert_eq!((sessions, rec.verdict.as_str()), (2, "none"));
}

/// A review begun at 1000 whose session runs on a clock that reads `at[n]`, then stays at the last.
fn clock<'a>(at: &'a [u64], reads: &'a Cell<usize>) -> impl Fn() -> u64 + 'a {
    move || {
        let n = reads.replace(reads.get() + 1);
        at[n.min(at.len() - 1)]
    }
}

#[test_id(tprp1fl)]
#[test]
fn after_a_preparation_longer_than_the_cutoff_each_ask_still_has_its_whole_cutoff() {
    let reads = Cell::new(0);
    // Prepared at 1140 (140 s), asked again at 1229, ended at 1300.
    let now = clock(&[1140, 1140, 1229, 1300], &reads);
    let (_f, _left, rec, sessions) = review_asked(
        Ok("Looks fine to me".into()),
        Some(Ok("VERDICT: clean".into())),
        &now,
    );
    assert_eq!((sessions, rec.verdict.as_str()), (2, "clean"));
    assert_eq!(rec.asks, [1140, 1229]);
    assert_eq!(
        (
            rec.preparations.as_slice(),
            rec.duration_secs,
            rec.deadline()
        ),
        (&[140][..], 160, 1319)
    );
    let (_, samples) = spira_otel::metrics::fixture::capture(|sink| {
        gate::test_review::session::push_outcome(sink, &rec)
    });
    let of = |name: &str| samples.iter().find(|s| s.name == name).map(|s| s.value);
    assert_eq!(
        (
            of("test_review_preparing_seconds"),
            of("test_review_seconds")
        ),
        (Some(140.0), Some(160.0))
    );
}

#[test_id(tprp2dd)]
#[test]
fn a_preparation_past_the_grace_is_a_death_each_time_and_the_last_one_says_it_was_slow() {
    use gate::test_review::admit::Admission;
    let f = fixture(true);
    let git = f.git();
    let deps = Deps_ {
        run: f.run(),
        answer: Ok("VERDICT: clean".into()),
        second: None,
        sessions: Cell::new(0),
        inputs: RefCell::new(Vec::new()),
    };
    let left = Left::default();
    for (session, took) in [(1, 151), (2, 160), (3, 170)] {
        let begun = 1000 * session;
        assert_eq!(
            start(&Call {
                now: begun,
                ..call(&f, &git, true)
            }),
            Started::Started
        );
        run_session(&deps, &left, &git, "main", "sp-x", &f.tip, &|| begun + took).unwrap();
        let rec = record::read(&f.run(), "sp-x", &f.tip).unwrap();
        assert_eq!(
            (u64::from(rec.sessions), rec.ended_by),
            (session, Some(EndedBy::Died))
        );
        if session < 3 {
            assert_eq!(admission_of(&f, &git, false), Admission::Begin);
            assert!(!rec.note().contains("slow"), "{}", rec.note());
        }
    }
    assert_eq!(deps.sessions.get(), 0, "no reviewer was asked");
    let said = "each preparation took, or had run when found dead: 151s, 160s, 170s";
    let Admission::Return(text) = admission_of(&f, &git, false) else {
        panic!("the third death returns the item")
    };
    assert!(text.contains(said), "{text}");
    let notes = left.notes.borrow();
    assert!(notes[2].1.contains(said), "{}", notes[2].1);
}

#[test_id(tprp3nx)]
#[test]
fn a_session_whose_record_another_reader_replaced_asks_nothing_and_ends_nothing() {
    let f = fixture(true);
    let git = f.git();
    assert_eq!(start(&call(&f, &git, true)), Started::Started);
    let deps = Deps_ {
        run: f.run(),
        answer: Ok("VERDICT: clean".into()),
        second: None,
        sessions: Cell::new(0),
        inputs: RefCell::new(Vec::new()),
    };
    let left = Left::default();
    // The clock is first read after the pack is built: the next session takes the record then.
    let now = || {
        let mut next = record::read(&f.run(), "sp-x", &f.tip).unwrap();
        next.sessions = 2;
        record::write(&f.run(), &next).unwrap();
        1030
    };
    run_session(&deps, &left, &git, "main", "sp-x", &f.tip, &now).unwrap();
    let rec = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    assert_eq!((rec.state, rec.sessions), (State::Running, 2));
    assert!(left.notes.borrow().is_empty());
}

#[test_id(tdy4h8z)]
#[test]
fn a_session_past_its_cutoff_ends_the_review_as_cut_with_no_verdict() {
    let (_f, left, rec, _) = review(Err(format!("{CUT} 60s cutoff")));
    assert_eq!(
        (rec.verdict.as_str(), rec.ended_by),
        ("none", Some(EndedBy::Cut))
    );
    assert!(rec.send_backs.is_empty());
    assert_eq!(
        (left.notes.borrow().len(), left.emitted.borrow().len()),
        (1, 1)
    );
}

#[test_id(t0ahz6e)]
#[test]
fn a_review_ended_by_a_pass_is_not_ended_again_by_its_late_session() {
    let f = fixture(true);
    let git = f.git();
    start(&call(&f, &git, true));
    let left = Left::default();
    let none = gate::test_review::verdict::Verdict::None("the gate passed".into());
    assert!(record::finish(
        &f.run(),
        &left,
        "sp-x",
        &f.tip,
        &Ending {
            verdict: &none,
            by: EndedBy::Pass,
            now: 1010
        },
        &|_, _| None
    ));
    assert!(!record::finish(
        &f.run(),
        &left,
        "sp-x",
        &f.tip,
        &Ending {
            verdict: &none,
            by: EndedBy::Session,
            now: 1020
        },
        &|_, _| None
    ));
    let rec = record::read(&f.run(), "sp-x", &f.tip).unwrap();
    assert_eq!(
        (rec.ended_by, rec.preparations.as_slice()),
        (Some(EndedBy::Pass), &[10][..])
    );
    assert_eq!(
        (left.notes.borrow().len(), left.emitted.borrow().len()),
        (1, 1)
    );
}

#[test_id(tr5hk9m)]
#[test]
fn the_rune_names_each_of_the_four_tools_and_none_it_lacks() {
    for t in tools::TOOLS {
        assert!(gate::test_review::PROMPT.contains(&format!("`{t}`")), "{t}");
    }
    assert!(!gate::test_review::PROMPT.contains("no tools"));
}

fn admission_of(f: &Fixture, git: &Git, refuting: bool) -> gate::test_review::admit::Admission {
    gate::test_review::admit::admission(&gate::test_review::admit::Ask {
        run: &f.run(),
        git,
        landing: "main",
        bead: "sp-x",
        tip: &f.tip,
        armed: true,
        refuting,
        now: 1030,
        fx: &Left::default(),
    })
}

#[test_id(tevo1cb)]
#[test]
fn a_member_cut_before_its_review_began_waits_for_it_and_then_for_its_end() {
    use gate::test_review::admit::Admission;
    let f = fixture(true);
    let git = f.git();
    assert_eq!(admission_of(&f, &git, false), Admission::Begin);
    assert_eq!(start(&call(&f, &git, true)), Started::Started);
    assert!(matches!(admission_of(&f, &git, false), Admission::Wait(_)));
}

#[test_id(tevo2sb)]
#[test]
fn a_member_sent_back_stays_out_whether_its_gate_has_passed_or_not() {
    use gate::test_review::admit::Admission;
    let line = "VERDICT: send-back\n- krate/tests/it.rs:10 — question 3 — reads the real clock\n"
        .to_string();
    let (f, _left, _rec, _) = review(Ok(line));
    let git = f.git();
    assert!(matches!(
        admission_of(&f, &git, false),
        Admission::Return(_)
    ));
    assert!(record::mark_gate_passed(&f.run(), "sp-x", &f.tip));
    let Admission::Return(text) = admission_of(&f, &git, false) else {
        panic!("a passed gate does not clear a send-back")
    };
    assert!(text.contains("krate/tests/it.rs:10"), "{text}");
}

#[test_id(tevo3nv)]
#[test]
fn a_tip_whose_review_gave_no_verdict_is_returned_and_a_tip_changing_no_test_is_admitted() {
    use gate::test_review::admit::Admission;
    let (f, _left, _rec, _) = review(Ok("Looks fine to me".into()));
    let git = f.git();
    let Admission::Return(text) = admission_of(&f, &git, false) else {
        panic!("no verdict is not a pass")
    };
    assert!(
        text.starts_with(gate::test_review::admit::NO_VERDICT),
        "{text}"
    );
    let none = fixture(false);
    assert_eq!(admission_of(&none, &none.git(), false), Admission::Admit);
}
