// A registered executor's attempt is settled only on its adapter's own answer: the reconciler
// reads the attempt's executor from a real control store, asks the fixture adapter, and takes
// only `ended` as the end. The units are scripted; the store and the adapter are real.

use std::sync::Arc;

use dwarf::executor::Cuts;
use runtime::ports::VirtualClock;
use runtime::units::{Exit, ScriptedUnits, UnitFacts, UnitState};
use serde_json::Value;
use testkit::lc_store::LcStore;
use worker_host::attempts::{self, Adapters, Attempts, LcAttempts, Reconciled};
use worker_host::sentinel_call::{self, Calling, Capacity};

pub(crate) const SLOT: &str = "spira-dwarf-builder-1.service";
pub(crate) const OTHER_SLOT: &str = "spira-dwarf-builder-2.service";

/// Only stops a hung adapter: a pass of this rig takes the adapter's own answer.
const HANG_CAP: &str = "60";

pub(crate) struct Rig {
    pub(crate) store: LcStore,
    attempts: LcAttempts,
    units: ScriptedUnits,
    pub(crate) root: testkit::TempDir,
    adapter: std::path::PathBuf,
}

pub(crate) fn rig() -> Rig {
    rig_with(&[])
}

pub(crate) fn rig_with(extra: &[(&str, &str)]) -> Rig {
    rig_on(LcStore::serving_with("host-attempts", extra))
}

/// A rig whose store judges its locks on a clock only [`LcStore::lapse_locks`] moves.
pub(crate) fn rig_on_lock_clock(extra: &[(&str, &str)]) -> Rig {
    rig_on(LcStore::serving_on_lock_clock("host-attempts", extra))
}

fn rig_on(store: LcStore) -> Rig {
    let root = testkit::TempDir::new("host-attempts-rig");
    let adapter = root.join("adapter");
    std::fs::create_dir_all(&adapter).unwrap();
    testkit::write_exe(
        adapter.join("adapter"),
        include_str!("../../../dwarf/tests/fixtures/executor-adapter.sh"),
    );
    std::fs::create_dir_all(root.join("run")).unwrap();
    std::fs::write(
        root.join("executors.toml"),
        format!(
            "[executor.far]\ncommand = [\"{}\"]\n",
            adapter.join("adapter").display()
        ),
    )
    .unwrap();
    std::fs::write(root.join("bare.toml"), "[persona.builder]\nmodel = \"m\"\n").unwrap();
    Rig {
        attempts: LcAttempts::socket(store.socket()),
        units: ScriptedUnits::new(Arc::new(VirtualClock::new(1_000_000))),
        store,
        root,
        adapter,
    }
}

impl Rig {
    pub(crate) fn adapters(&self, doc: &str) -> Adapters {
        Adapters {
            spec: self.root.join(doc).display().to_string(),
            run_dir: self.root.join("run"),
            cuts: Cuts::default(),
        }
    }

    pub(crate) fn lc(&self, args: &[&str]) -> (i32, String) {
        let r = self.attempts.0.call(args).expect("the store answers");
        let text = if r.code == 0 { r.out.clone() } else { r.why() };
        (r.code, text)
    }

    pub(crate) fn ok(&self, args: &[&str]) -> Value {
        let (code, text) = self.lc(args);
        assert_eq!(code, 0, "{args:?}: {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    pub(crate) fn show(&self, id: &str) -> Value {
        self.ok(&["show-attempt", id])
    }

    pub(crate) fn reserve(&self, slot: &str) -> String {
        self.attempts.reserve("builder", "local", slot).unwrap()
    }

    pub(crate) fn reserve_result(&self, slot: &str) -> Result<String, String> {
        self.attempts.reserve("builder", "local", slot)
    }

    pub(crate) fn on_executor(&self, slot: &str, state: &str) -> String {
        let id = self.reserve(slot);
        self.ok(&["executor-attempt", &id, "--executor", "far"]);
        self.ok(&["start-attempt", &id]);
        self.ok(&["run-attempt", &id]);
        if state == "CANCELLING" {
            self.ok(&["cancel-attempt", &id]);
        }
        id
    }

    pub(crate) fn adapter_says(&self, status: &str) {
        std::fs::write(self.adapter.join("status-answer"), status).unwrap();
    }

    pub(crate) fn answer(&self, name: &str, text: &str) {
        std::fs::write(self.adapter.join(name), text).unwrap();
    }

    pub(crate) fn unanswer(&self, name: &str) {
        let _ = std::fs::remove_file(self.adapter.join(name));
    }

    pub(crate) fn adapter_dir(&self) -> &std::path::Path {
        &self.adapter
    }

    pub(crate) fn run_dir(&self) -> std::path::PathBuf {
        self.root.join("run")
    }

    /// Lets every `held` answer reach its caller.
    pub(crate) fn release(&self) {
        self.flag("release");
    }

    pub(crate) fn flag(&self, name: &str) {
        std::fs::write(self.adapter.join(name), "").unwrap();
    }

    pub(crate) fn stops(&self) -> String {
        std::fs::read_to_string(self.adapter.join("stops")).unwrap_or_default()
    }

    pub(crate) fn pass(&self) -> Reconciled {
        self.pass_with("executors.toml", 0)
    }

    fn pass_with(&self, doc: &str, now: i64) -> Reconciled {
        let fresh = LcAttempts::socket(self.store.socket());
        let adapters = Adapters {
            cuts: Cuts {
                probe: HANG_CAP,
                step: HANG_CAP,
            },
            ..self.adapters(doc)
        };
        attempts::reconcile(&fresh, &self.units, &adapters, now).expect("a pass runs")
    }

    fn restart(&self) {
        let _ = std::fs::remove_dir_all(self.root.join("run"));
        std::fs::create_dir_all(self.root.join("run")).unwrap();
    }

    pub(crate) fn unit_ended(&self, slot: &str, code: i32) {
        self.units.install(
            slot,
            UnitFacts {
                state: UnitState::Inactive,
                exit: Some(Exit::Code(code)),
                ..UnitFacts::absent()
            },
        );
    }

    fn unit_live(&self, slot: &str) {
        self.units.install(
            slot,
            UnitFacts {
                state: UnitState::Active,
                ..UnitFacts::absent()
            },
        );
    }
}

pub(crate) fn held_open(rig: &Rig, id: &str, state: &str) -> Value {
    let shown = rig.show(id);
    assert_eq!(shown["state"], state, "{shown}");
    assert_eq!(shown["holds_slot"], true, "{shown}");
    shown
}

pub(crate) fn unanswered_why(done: &Reconciled, id: &str) -> String {
    done.unanswered
        .iter()
        .find(|(a, _)| a == id)
        .unwrap_or_else(|| panic!("{id} is not unanswered: {done:?}"))
        .1
        .clone()
}

fn cancelling_and_lost(rig: &Rig) -> String {
    let id = rig.on_executor(SLOT, "CANCELLING");
    rig.flag("fail-stop");
    rig.adapter_says("running");
    rig.restart();
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    id
}

#[test_id(td1rtsy)]
#[test]
fn a_cancelling_attempt_whose_unit_is_gone_stays_held_until_its_adapter_confirms_and_the_pass_asks_it_to_stop(
) {
    let rig = rig();
    let id = cancelling_and_lost(&rig);
    let shown = held_open(&rig, &id, "CANCELLING");
    assert_eq!(shown["executor"], "far");
    assert!(shown["awaiting_since"].is_i64(), "{shown}");
    let why = shown["awaiting_why"].as_str().unwrap();
    assert!(why.contains("running"), "{why}");
    let done = rig.pass();
    assert!(unanswered_why(&done, &id).contains("running"));
    assert!(rig.stops().contains(&id), "{:?}", rig.stops());
    for succeeds in [None, Some(id.as_str())] {
        let mut args = vec![
            "reserve-attempt",
            "--rune",
            "builder",
            "--worker",
            "local",
            "--slot",
            SLOT,
        ];
        if let Some(s) = succeeds {
            args.extend(["--succeeds", s]);
        }
        let (code, text) = rig.lc(&args);
        assert_eq!(code, 3, "{text}");
        assert!(text.contains("release-attempt"), "{text}");
    }
}

#[test_id(thclszf)]
#[test]
fn a_running_attempt_whose_unit_is_gone_stays_held_until_its_adapter_confirms() {
    let rig = rig();
    let id = rig.on_executor(SLOT, "RUNNING");
    rig.adapter_says("running");
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    unanswered_why(&done, &id);
    held_open(&rig, &id, "RUNNING");
    let (code, text) = rig.lc(&[
        "reserve-attempt",
        "--rune",
        "builder",
        "--worker",
        "local",
        "--slot",
        SLOT,
        "--succeeds",
        &id,
    ]);
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("release-attempt"), "{text}");
    held_open(&rig, &id, "RUNNING");
}

#[test_id(twx9pwh)]
#[test]
fn a_live_unit_is_not_asked_and_an_ended_answer_settles_nothing_until_the_unit_is_gone() {
    let rig = rig();
    let running = rig.on_executor(SLOT, "RUNNING");
    let started = rig.reserve(OTHER_SLOT);
    rig.ok(&["executor-attempt", &started, "--executor", "far"]);
    rig.ok(&["start-attempt", &started]);
    rig.unit_live(SLOT);
    rig.unit_live(OTHER_SLOT);
    rig.adapter_says("ended");
    let done = rig.pass();
    assert_eq!(done.steps, [(started.clone(), "run".to_string())]);
    assert!(done.unanswered.is_empty(), "{done:?}");
    assert_eq!(rig.show(&running)["state"], "RUNNING");
    assert!(
        !std::fs::read_to_string(rig.adapter.join("verbs"))
            .unwrap_or_default()
            .contains("status"),
        "the adapter was asked while the unit lived"
    );
    rig.unit_ended(SLOT, 0);
    let done = rig.pass();
    assert_eq!(done.steps, [(running.clone(), "completed".to_string())]);
    assert_eq!(rig.show(&running)["holds_slot"], false);
}

#[test_id(t4b1lh4)]
#[test]
fn an_attempt_the_store_holds_terminal_refuses_to_record_an_executor_naming_its_state() {
    let rig = rig();
    let id = rig.reserve(SLOT);
    rig.ok(&["settle-attempt", &id, "--to", "FAILED", "--why", "x"]);
    let (code, text) = rig.lc(&["executor-attempt", &id, "--executor", "far"]);
    assert_eq!(code, 3, "{text}");
    assert!(text.contains(&id) && text.contains("FAILED"), "{text}");
}

#[test_id(t1qjcb8)]
#[test]
fn a_confirmed_end_settles_the_attempt_once_frees_the_slot_and_leaves_a_successor_alone() {
    let rig = rig();
    let id = cancelling_and_lost(&rig);
    rig.adapter_says(&format!("ended:{id}"));
    let first = rig.pass();
    assert_eq!(first.steps, [(id.clone(), "cancelled".to_string())]);
    let second = rig.pass();
    assert_eq!(second, Reconciled::default());
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "CANCELLED", "{shown}");
    assert_eq!(shown["holds_slot"], false, "{shown}");
    let next = rig.reserve(SLOT);
    for args in [
        vec![
            "settle-attempt",
            &id,
            "--to",
            "COMPLETED",
            "--why",
            "late",
            "--fence",
            "1.0",
        ],
        vec!["attempt-output", &id, "--text", "late", "--fence", "1.0"],
    ] {
        let (code, text) = rig.lc(&args);
        assert_eq!(code, 3, "{args:?}: {text}");
    }
    let successor = rig.show(&next);
    assert_eq!(successor["state"], "RESERVED", "{successor}");
    assert_eq!(successor["holds_slot"], true, "{successor}");
}

#[test_id(t6cyib3)]
#[test]
fn an_answer_about_another_attempt_or_no_answer_is_no_confirmation() {
    let rig = rig();
    let id = rig.on_executor(SLOT, "CANCELLING");
    rig.restart();
    let other = format!("ended:{id}-other");
    for (answer, without_status) in [
        (other.as_str(), false),
        ("fail", false),
        ("twice", false),
        ("silent", false),
        ("ended", true),
    ] {
        rig.adapter_says(answer);
        if without_status {
            rig.flag("without-status");
        }
        let done = rig.pass();
        assert!(done.steps.is_empty(), "{answer}: {done:?}");
        unanswered_why(&done, &id);
        held_open(&rig, &id, "CANCELLING");
    }
    assert!(rig.adapter.join("stopped").exists(), "its stop exited 0");
}

#[test_id(td7cfyl)]
#[test]
fn an_executor_the_config_no_longer_registers_leaves_the_attempt_open_and_says_so() {
    let rig = rig();
    let id = rig.on_executor(SLOT, "RUNNING");
    rig.adapter_says(&format!("ended:{id}"));
    let done = rig.pass_with("bare.toml", 0);
    assert!(done.steps.is_empty(), "{done:?}");
    let why = unanswered_why(&done, &id);
    assert!(why.contains("not registered"), "{why}");
    let shown = held_open(&rig, &id, "RUNNING");
    assert!(shown["awaiting_why"]
        .as_str()
        .unwrap()
        .contains("not registered"));
}

#[test_id(twrnr9c)]
#[test]
fn a_reserved_attempt_that_records_an_executor_is_not_settled_by_the_grace_and_one_that_records_none_is(
) {
    let rig = rig();
    let held = rig.reserve(SLOT);
    rig.ok(&["executor-attempt", &held, "--executor", "far"]);
    let bare = rig.reserve(OTHER_SLOT);
    let late = rig.show(&held)["reserved_at"].as_i64().unwrap() + attempts::RESERVED_GRACE_S + 1;
    let done = rig.pass_with("executors.toml", late);
    assert_eq!(done.steps, [(bare.clone(), "failed".to_string())]);
    unanswered_why(&done, &held);
    held_open(&rig, &held, "RESERVED");
    let settled = rig.show(&bare);
    assert_eq!(settled["state"], "FAILED", "{settled}");
    assert!(settled["outcome"]
        .as_str()
        .unwrap()
        .contains("never started"));
}

#[test_id(txa8p6k)]
#[test]
fn a_local_attempt_settles_from_its_units_facts_as_before() {
    let rig = rig();
    let cancelling = rig.reserve(SLOT);
    rig.ok(&["start-attempt", &cancelling]);
    rig.ok(&["cancel-attempt", &cancelling]);
    let running = rig.reserve(OTHER_SLOT);
    rig.ok(&["run-attempt", &running]);
    rig.unit_ended(OTHER_SLOT, 3);
    let done = rig.pass();
    let mut steps = done.steps.clone();
    steps.sort();
    assert_eq!(
        steps,
        [
            (cancelling.clone(), "cancelled".to_string()),
            (running.clone(), "failed".to_string())
        ]
    );
    assert_eq!(rig.show(&cancelling)["state"], "CANCELLED");
    assert_eq!(rig.show(&running)["state"], "FAILED");
}

#[test_id(t86tcqc)]
#[test]
fn an_operator_release_settles_an_awaiting_attempt_once_names_who_and_why_and_refuses_the_rest() {
    let rig = rig();
    let id = cancelling_and_lost(&rig);
    let live = rig.on_executor(OTHER_SLOT, "RUNNING");
    rig.unit_live(OTHER_SLOT);
    rig.pass();
    let args = [
        "release-attempt",
        &id,
        "--by",
        "ryan",
        "--why",
        "worker zone gone",
    ];
    let first = rig.ok(&args);
    assert_eq!(first["state"], "CANCELLED", "{first}");
    let outcome = first["outcome"].as_str().unwrap();
    for needle in ["ryan", "worker zone gone", "far"] {
        assert!(outcome.contains(needle), "{outcome}");
    }
    let shown = rig.show(&id);
    assert_eq!(shown["holds_slot"], false, "{shown}");
    let again = rig.ok(&args);
    assert_eq!(again["outcome"], first["outcome"]);
    let audit = rig.ok(&["attempt-audit", &id]);
    assert!(
        audit["audit"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["actor"] == "ryan" && l["release"] == true),
        "{audit}"
    );
    let (code, text) = rig.lc(&["release-attempt", &live, "--by", "ryan", "--why", "x"]);
    assert_eq!(code, 3, "{text}");
    assert!(text.contains("RUNNING"), "{text}");
    for missing in [
        vec!["release-attempt", &live, "--why", "x"],
        vec!["release-attempt", &live, "--by", "ryan"],
    ] {
        let (code, text) = rig.lc(&missing);
        assert_eq!(code, 3, "{missing:?}: {text}");
    }
}

/// A dwarf's start as `sentinel-call.unit_start` sends it, with the built program as the release's.
struct Starting<'a> {
    rig: &'a Rig,
    run: std::path::PathBuf,
}

impl Calling for Starting<'_> {
    fn attempts(&self) -> &dyn Attempts {
        &self.rig.attempts
    }
    fn run_dir(&self) -> &std::path::Path {
        &self.run
    }
    fn skew(&self) -> Option<String> {
        None
    }
    fn capacity(&self, _: &str) -> Capacity {
        Capacity::Clear
    }
    fn home(&self) -> Result<std::path::PathBuf, String> {
        Ok(self.rig.root.join("home"))
    }
    fn dwarf(&self) -> Result<String, String> {
        Ok("rel/bin/dwarf".into())
    }
    fn unit_env(&self) -> Result<Vec<(String, String)>, String> {
        Ok(vec![])
    }
    fn cpu_weight(&self) -> Result<u64, String> {
        Ok(30)
    }
    fn stop_post(&self) -> Result<Vec<String>, String> {
        Ok(vec![
            self.rig.root.join("testenv").display().to_string(),
            "session-reap".into(),
        ])
    }
    fn recorder(&self) -> Result<String, String> {
        Ok(testkit::bin_exe("worker-host").display().to_string())
    }
}

impl Rig {
    /// Starts a dwarf through the start path and reconciles its attempt to `RUNNING`.
    fn started_dwarf(&self, executor: Option<&str>) -> (String, String) {
        let home = self.root.join("home/runes");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("builder.rune"), "RUNE_NAME=builder\n").unwrap();
        testkit::write_exe(
            self.root.join("testenv"),
            &format!(
                "#!/bin/sh\necho \"$@\" >>{}\n",
                self.root.join("reaps").display()
            ),
        );
        self.units
            .script(sentinel_call::NAME, 3_600_000, Exit::Code(0));
        let calling = Starting {
            rig: self,
            run: self.root.join("run"),
        };
        let started = sentinel_call::unit_start(
            &calling,
            &self.units,
            r#"{"rune":"builder","key":"builder-7-1","require_express":false}"#,
        )
        .expect("the dwarf starts");
        let slot = serde_json::from_str::<Value>(&started).unwrap()["name"]
            .as_str()
            .unwrap()
            .to_string();
        let id = self
            .attempts
            .open()
            .unwrap()
            .into_iter()
            .find(|a| a.slot == slot)
            .expect("an attempt holds the slot")
            .attempt_id;
        if let Some(name) = executor {
            self.ok(&["executor-attempt", &id, "--executor", name]);
        }
        self.pass();
        assert_eq!(self.show(&id)["state"], "RUNNING");
        (slot, id)
    }

    /// The main process ends as systemd reports it to `ExecStopPost`, each command running in
    /// turn and the first failure ending the list, then the unit is collected.
    fn main_ends(&self, slot: &str, code: &str, status: &str) {
        for argv in self.units.props(slot).exec_stop_post {
            #[allow(
                clippy::disallowed_methods,
                reason = "test scaffolding: stands in for the unit manager running ExecStopPost"
            )]
            let ran = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .env_clear()
                .env("EXIT_CODE", code)
                .env("EXIT_STATUS", status)
                .status()
                .expect("ExecStopPost runs");
            assert!(ran.success(), "{argv:?}: {ran}");
        }
        self.units.install(slot, UnitFacts::absent());
    }

    fn exit_records(&self) -> usize {
        std::fs::read_dir(self.root.join("run/attempt-exits")).map_or(0, |d| d.count())
    }

    fn settled(&self, id: &str, state: &str) -> String {
        let shown = self.show(id);
        assert_eq!(shown["state"], state, "{shown}");
        assert_eq!(shown["holds_slot"], false, "{shown}");
        shown["outcome"].as_str().unwrap().to_string()
    }
}

/// A registered executor's attempt stays held while its adapter says `running`, then ends.
fn adapter_confirms_after_running(rig: &Rig, id: &str) {
    rig.adapter_says("running");
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    unanswered_why(&done, id);
    held_open(rig, id, "RUNNING");
    rig.adapter_says(&format!("ended:{id}"));
    rig.pass();
}

#[test_id(tflih9b)]
#[test]
fn a_local_dwarf_that_exited_0_and_was_collected_is_completed() {
    let rig = rig();
    let (slot, id) = rig.started_dwarf(None);
    rig.main_ends(&slot, "exited", "0");
    let done = rig.pass();
    assert_eq!(done.steps, [(id.clone(), "completed".to_string())]);
    rig.settled(&id, "COMPLETED");
    assert_eq!(rig.exit_records(), 0, "the record ends with the attempt");
    let reaps = std::fs::read_to_string(rig.root.join("reaps")).unwrap();
    assert_eq!(reaps, "session-reap\n");
}

#[test_id(tz7mn62)]
#[test]
fn a_registered_dwarf_that_exited_0_is_completed_only_once_its_adapter_confirms() {
    let rig = rig();
    let (slot, id) = rig.started_dwarf(Some("far"));
    rig.main_ends(&slot, "exited", "0");
    adapter_confirms_after_running(&rig, &id);
    rig.settled(&id, "COMPLETED");
    assert_eq!(rig.exit_records(), 0);
}

#[test_id(te2duk8)]
#[test]
fn a_collected_dwarf_that_exited_non_zero_or_was_killed_is_failed_naming_how() {
    for executor in [None, Some("far")] {
        for (code, status, named) in [
            ("exited", "3", "code 3"),
            ("killed", "TERM", "killed by signal TERM"),
        ] {
            let rig = rig();
            let (slot, id) = rig.started_dwarf(executor);
            rig.main_ends(&slot, code, status);
            match executor {
                None => drop(rig.pass()),
                Some(_) => adapter_confirms_after_running(&rig, &id),
            }
            let outcome = rig.settled(&id, "FAILED");
            assert!(outcome.contains(named), "{executor:?}: {outcome}");
        }
    }
}

#[test_id(tyfo9vu)]
#[test]
fn an_exit_nothing_witnessed_is_said_to_be_unwitnessed() {
    for executor in [None, Some("far")] {
        let rig = rig();
        let (slot, id) = rig.started_dwarf(executor);
        rig.units.install(&slot, UnitFacts::absent());
        match executor {
            None => drop(rig.pass()),
            Some(_) => adapter_confirms_after_running(&rig, &id),
        }
        let outcome = rig.settled(&id, "FAILED");
        assert!(outcome.contains("no exit was witnessed"), "{outcome}");
        assert!(!outcome.contains("None"), "{outcome}");
    }
}

#[test_id(tzdg3r2)]
#[test]
fn an_exit_record_left_by_an_attempt_settled_elsewhere_is_removed_by_the_next_pass() {
    let rig = rig();
    let (slot, id) = rig.started_dwarf(Some("far"));
    rig.main_ends(&slot, "exited", "0");
    rig.ok(&["settle-attempt", &id, "--to", "FAILED", "--why", "released"]);
    assert_eq!(rig.exit_records(), 1);
    rig.pass();
    assert_eq!(rig.exit_records(), 0);
}

#[test_id(tqtb0ps)]
#[test]
fn an_exit_that_cannot_be_recorded_still_reaps_the_session_and_reads_as_unwitnessed() {
    let rig = rig();
    let (slot, id) = rig.started_dwarf(None);
    std::fs::write(rig.root.join("run/attempt-exits"), "").unwrap();
    rig.main_ends(&slot, "exited", "0");
    let reaps = std::fs::read_to_string(rig.root.join("reaps")).unwrap();
    assert_eq!(reaps, "session-reap\n");
    rig.pass();
    let outcome = rig.settled(&id, "FAILED");
    assert!(outcome.contains("no exit was witnessed"), "{outcome}");
}
