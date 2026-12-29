use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::PathBuf;

use lifecycle::mending::{MendingRow, MendingState};
use runtime::ports::VirtualClock;
use state_store::{Backend, Config, Contract, MemBackend, Object, Ports, Request, Txn};

use super::Store;
use spira_config::runes::{Partition, PartitionsStamp};

use crate::control::claimable::{self, Inputs, FIXED};
use crate::control::keys;
use crate::control::records::encode;
use crate::control::state::{self, Call};
use crate::control::store::counting::Counting;
use crate::control::store::{MendRecord, MendingRecord};

const AT: i64 = 1_767_225_600;
const T1: &str = "1111111111111111111111111111111111111111";
const T2: &str = "2222222222222222222222222222222222222222";
const FACTS: &str = r#"{"changes":[],"member_files":[],"required_checks":[],"checked":[]}"#;

/// The unit-test inputs, with a mail root of the rig's own: a note is delivered in process.
struct Mailed(testkit::TempDir, std::cell::RefCell<Vec<u32>>);

impl Mailed {
    fn sent(&self, mailbox: &str) -> Vec<String> {
        let new = self.0.path().join("mail").join(mailbox).join("new");
        let Ok(dir) = std::fs::read_dir(new) else {
            return Vec::new();
        };
        dir.map(|f| std::fs::read_to_string(f.unwrap().path()).unwrap())
            .collect()
    }
}

impl Inputs for Mailed {
    fn running_start(&self, pid: u32) -> Option<u64> {
        (!self.1.borrow().contains(&pid)).then_some(7)
    }
    /// Every pid but 1 is a `work test`.
    fn command_line(&self, pid: u32) -> Option<Vec<String>> {
        let argv: [&str; 2] = match pid {
            1 => ["sbin/init", "test"],
            _ => ["r/model-bin/work", "test"],
        };
        Some(argv.map(String::from).to_vec())
    }
    fn compile_bound_s(&self) -> Result<u64, String> {
        Ok(1_000)
    }
    fn check_bound_s(&self) -> Result<u64, String> {
        Ok(2_000)
    }
    fn mail_env(&self) -> Result<mail::env::Env, String> {
        let root = self.0.path();
        let home = spira_config::resolve::locate_home_for_process()?;
        Ok(mail::env::Env {
            mail_root: root.join("mail"),
            kinds_dir: match root.join("no-kinds").exists() {
                true => root.join("no-kinds"),
                false => home.join("mail/kinds"),
            },
            index_file: root.join("index"),
            mute: false,
            loom_budget_ms: 1000,
            repeat_window_s: 0,
            tidy_fresh_s: 0,
            id_prefix: "sp".into(),
            ask_label: "needs-x".into(),
            db: String::new(),
            bd_conn_retries: 1,
            operator_actor: "operator".into(),
            run_dir: root.join("run"),
            statute_guards: home.join("statute-guards").display().to_string(),
            statute_dir: Default::default(),
            home,
            mail_from: None,
            lint_considered: None,
            repeat_considered: None,
            operator_considered: None,
            statute_considered: None,
            allow_blocking: false,
            bead_id: None,
            lock_timeout_ms: 1000,
            condition: None,
        })
    }
    fn row_prefix(&self) -> Result<String, String> {
        FIXED.row_prefix()
    }
    fn config(&self) -> Result<claimable::Config, String> {
        FIXED.config()
    }
    fn statuses(&self, ids: &[String]) -> Result<BTreeMap<String, (String, String)>, String> {
        FIXED.statuses(ids)
    }
    fn items(
        &self,
        _watermark: Option<u64>,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        FIXED.items(None, ids)
    }
    fn claim_items(
        &self,
        _watermark: Option<u64>,
        ids: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        FIXED.claim_items(None, ids)
    }
    fn run_dir(&self) -> Result<PathBuf, String> {
        FIXED.run_dir()
    }
    fn partitions(&self, config: &claimable::Config) -> Result<Vec<Partition>, String> {
        FIXED.partitions(config)
    }
    fn partitions_stamp(&self) -> Result<PartitionsStamp, String> {
        FIXED.partitions_stamp()
    }
}

struct Rig<B: Backend = MemBackend> {
    s: Store<B>,
    n: Cell<u64>,
    mail: Mailed,
}

impl Rig {
    fn new() -> Self {
        Rig::on(MemBackend::new())
    }
}

impl<B: Backend> Rig<B> {
    fn on(b: B) -> Self {
        let c = Contract::open(
            b,
            Ports::virtual_clock(&VirtualClock::new(AT as u64 * 1_000)),
            Config {
                min_lock_ttl_ms: 1_000,
            },
        )
        .unwrap();
        Rig {
            s: Store::new(c, 1_000),
            n: Cell::new(0),
            mail: Mailed(testkit::TempDir::new("mending-mail"), Default::default()),
        }
    }

    fn lc(&self, argv: &[&str]) -> (i32, String) {
        self.lc_at(AT, argv)
    }

    fn lc_at(&self, now: i64, argv: &[&str]) -> (i32, String) {
        self.n.set(self.n.get() + 1);
        let req = Request::new(&format!("r{}", self.n.get()), "test", "t");
        let args: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        state::run(
            &self.s,
            &args,
            &Call {
                now,
                request: &req.id,
                inputs: &self.mail,
            },
        )
    }

    fn row_state_at(&self, pass: u32, suite: &str) -> MendingState {
        self.s
            .mending("b-1", pass, suite)
            .unwrap()
            .unwrap()
            .row
            .state
    }

    fn ok(&self, argv: &[&str]) -> String {
        let (rc, out) = self.lc(argv);
        assert_eq!(rc, 0, "{argv:?}: {out}");
        out
    }

    fn event(&self, machine: &str, key: &str, expect: &str, version: u64, kind: &str) -> String {
        let v = version.to_string();
        self.ok(&[
            "event",
            machine,
            key,
            "--expect",
            expect,
            "--version",
            &v,
            "--actor",
            "test",
            "--kind",
            kind,
        ])
    }

    fn round_version(&self) -> u64 {
        self.s.batch("b-1").unwrap().unwrap().1.value.row.version
    }

    /// A round of sp-a at T1, its first pass running suites.
    fn suites(&self) {
        self.ok(&["create-bead", "sp-a", "--repo", "spira", "--ready"]);
        let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":1767229200}}"#;
        self.event("bead", "sp-a", "READY", 0, claim);
        self.event(
            "bead",
            "sp-a",
            "WORKING",
            1,
            &format!(r#"{{"Submit":{{"tip":"{T1}"}}}}"#),
        );
        self.ok(&[
            "cut",
            "b-1",
            "--repo",
            "spira",
            "--head",
            "H",
            "--base",
            "B",
            "--members",
            &format!("sp-a:{T1}"),
            "--actor",
            "test",
        ]);
        let v = self.round_version();
        self.event(
            "batch",
            "b-1",
            "OPEN",
            v,
            r#"{"PassStarted":{"n":1,"head":"H"}}"#,
        );
        self.event(
            "batch",
            "b-1",
            "CI_RUNNING",
            v + 1,
            r#"{"SuitesStarted":{"n":1}}"#,
        );
    }

    fn fail(&self, suite: &str) -> String {
        let kind = format!(r#"{{"Failed":{{"suite":"{suite}","n":1}}}}"#);
        self.event("batch", "b-1", "CI_RUNNING", self.round_version(), &kind)
    }

    fn mend_of_another_batch(&self, bead: &str, from: &str, tip: &str) {
        let m = MendRecord {
            batch_id: "b-0".into(),
            pass: 1,
            suite: "s".into(),
            bead_id: bead.into(),
            from_tip: from.into(),
            tip: tip.into(),
            checked: vec![],
            diagnosis: None,
            at: AT - 10,
            opened_at: AT - 10,
        };
        let key = keys::mend(bead, 1, 0);
        let req = Request::new("seed", "test", "t");
        self.s
            .contract()
            .txn(
                &Txn::new().put(&key, Object::new(serde_json::to_value(&m).unwrap())),
                &req,
            )
            .unwrap();
    }

    fn row_state(&self, suite: &str) -> MendingState {
        self.s.mending("b-1", 1, suite).unwrap().unwrap().row.state
    }

    fn pickup(&self, suite: &str, deadline: &str) {
        self.ok(&[
            "mending",
            "pickup",
            "b-1",
            "--pass",
            "1",
            "--suite",
            suite,
            "--deadline-secs",
            deadline,
            "--actor",
            "mender",
        ]);
    }

    fn mend(&self, suite: &str, members: &str) -> (i32, String) {
        self.mend_as("mender", FACTS, suite, members)
    }

    fn mend_fenced(&self, actor: &str, facts: &str, suite: &str, members: &str) -> (i32, String) {
        self.mend_with(actor, facts, r#"["gate/"]"#, suite, members)
    }

    fn mend_as(&self, actor: &str, facts: &str, suite: &str, members: &str) -> (i32, String) {
        self.mend_with(actor, facts, "[]", suite, members)
    }

    fn mend_with(
        &self,
        actor: &str,
        facts: &str,
        fences: &str,
        suite: &str,
        members: &str,
    ) -> (i32, String) {
        self.lc(&[
            "mending",
            "mend",
            "b-1",
            "--pass",
            "1",
            "--suite",
            suite,
            "--members",
            members,
            "--facts",
            facts,
            "--fences",
            fences,
            "--actor",
            actor,
        ])
    }
}

#[test_id(tqxqjkp)]
#[test]
fn a_failed_suite_opens_its_mending_row_in_the_events_txn_and_is_recorded_once() {
    let r = Rig::new();
    r.suites();
    assert_eq!(r.fail("test-a.sh"), "");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Waiting);
    let row =
        r.s.contract()
            .get(&keys::mending("b-1#1#test-a.sh"))
            .unwrap()
            .unwrap();
    let round = r.s.batch("b-1").unwrap().unwrap().1;
    assert_eq!(row.mod_rev.main, round.mod_rev.main, "one txn");
    let v = r.round_version();
    assert_eq!(
        r.fail("test-a.sh"),
        "already recorded: test-a.sh failed in pass 1"
    );
    assert_eq!(r.round_version(), v, "a second Failed writes nothing");
}

#[test_id(td6e13j)]
#[test]
fn a_mend_moves_the_branch_the_next_mender_builds_on_and_a_stale_one_returns_the_failure() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.fail("test-b.sh");
    r.pickup("test-a.sh", "600");
    assert_eq!(
        r.mend("test-a.sh", &format!("sp-a:{T1}:{T2}")),
        (0, "MENDED".into())
    );
    assert_eq!(
        r.ok(&["mending", "tips", "--batch", "b-1", "--beads", "sp-a,sp-x"]),
        format!(r#"{{"sp-a":"{T2}","sp-x":null}}"#)
    );
    r.pickup("test-b.sh", "600");
    let (rc, out) = r.mend("test-b.sh", &format!("sp-a:{T1}:{T2}"));
    assert_eq!(rc, 3, "{out}");
    assert!(
        out.contains("StaleTip") && out.ends_with("the failure is returned"),
        "{out}"
    );
    assert_eq!(r.row_state("test-b.sh"), MendingState::Returned);
}

#[test_id(tncy86b)]
#[test]
fn a_mend_that_must_be_reported_is_recorded_without_an_ask_and_told_to_the_concierge_once() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "600");
    let facts = r#"{"changes":[{"path":"gate/src/lib.rs","added":3,"deleted":1},{"path":"queue/tests/it.rs","added":1,"deleted":2}],"member_files":["queue/tests/it.rs"],"required_checks":["crate:gate"],"checked":["crate:gate"]}"#;
    let members = format!("sp-a:{T1}:{T2},sp-abcde1:{T2}:{T1}");
    let mend = || r.mend_fenced("mender", facts, "test-a.sh", &members);
    assert_eq!(mend(), (0, "MENDED".into()));

    let listed: serde_json::Value =
        serde_json::from_str(&r.ok(&["mending", "list", "--batch", "b-1"])).unwrap();
    let row = &listed[0];
    assert_eq!(
        (&row["batch_id"], &row["pass"], &row["suite"]),
        (&"b-1".into(), &1.into(), &"test-a.sh".into())
    );
    let report = &row["report"];
    assert_eq!(
        report["reasons"],
        serde_json::json!([
            "gate/src/lib.rs is gate or fence code",
            "gate/src/lib.rs is outside every member's diff",
            "queue/tests/it.rs changes a test's expectation (2 lines removed)",
        ])
    );
    assert_eq!(
        report["members"],
        serde_json::json!([format!("sp-a {T1}..{T2}"), format!("sp-abcde1 {T2}..{T1}")])
    );
    assert_eq!(
        report["revert"],
        serde_json::json!([
            format!("on spira/sp-a: git revert --no-edit {T1}..{T2}"),
            format!("on spira/sp-abcde1: git revert --no-edit {T2}..{T1}"),
        ])
    );

    let told = r.mail.sent("concierge");
    assert_eq!(told.len(), 1, "{told:?}");
    for part in [
        "X-Spira-Kind: note",
        "b-1",
        "pass 1",
        "test-a.sh",
        "gate/src/lib.rs is gate or fence code",
        "queue/tests/it.rs changes a test's expectation",
        &format!("sp-abcde1 {T2}..{T1}"),
        &format!("git revert --no-edit {T1}..{T2}"),
    ] {
        assert!(told[0].contains(part), "{part}: {}", told[0]);
    }
    assert_eq!(r.mail.sent("operator"), Vec::<String>::new());
    assert!(r.s.asks().unwrap().is_empty(), "no ask row");

    let (rc, out) = mend();
    assert_eq!(rc, 3, "{out}");
    assert_eq!(r.mail.sent("concierge").len(), 1, "told once");
}

#[test_id(tc9x3vb)]
#[test]
fn a_return_that_mends_others_records_both_or_neither_and_tells_the_concierge() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "600");
    let members = format!("sp-a:{T1}:{T2}");
    let answer = |checked: &str| {
        let facts = format!(
            r#"{{"changes":[{{"path":"gate/src/lib.rs","added":1,"deleted":0}}],"member_files":[],"required_checks":["crate:gate"],"checked":[{checked}]}}"#
        );
        r.lc(&[
            "mending",
            "mend",
            "b-1",
            "--pass",
            "1",
            "--suite",
            "test-a.sh",
            "--members",
            &members,
            "--facts",
            &facts,
            "--fences",
            "[]",
            "--returns",
            "sp-abcde1",
            "--diagnosis",
            "bad at x/y.rs:9",
            "--actor",
            "mender",
        ])
    };
    let tips = || r.ok(&["mending", "tips", "--batch", "b-1", "--beads", "sp-a"]);

    let (rc, out) = answer("");
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("crate:gate"), "{out}");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Mending);
    assert_eq!(tips(), r#"{"sp-a":null}"#);

    assert_eq!(answer(r#""crate:gate""#), (0, "RETURNED".into()));
    let row = r.s.mending("b-1", 1, "test-a.sh").unwrap().unwrap().row;
    assert_eq!(row.returned, ["sp-abcde1"]);
    assert_eq!(row.diagnosis.as_deref(), Some("bad at x/y.rs:9"));
    assert_eq!(tips(), format!(r#"{{"sp-a":"{T2}"}}"#));
    let told = r.mail.sent("concierge");
    assert!(
        told.len() == 1 && told[0].contains(&format!("git revert --no-edit {T1}..{T2}")),
        "{told:?}"
    );
}

#[test_id(tzofz6i)]
#[test]
fn a_note_that_cannot_be_delivered_leaves_the_mend_taken_and_the_message_on_the_alarm_record() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "600");
    std::fs::write(r.mail.0.path().join("no-kinds"), "").unwrap();
    let facts = r#"{"changes":[{"path":"gate/src/lib.rs","added":1,"deleted":0}],"member_files":["gate/src/lib.rs"],"required_checks":[],"checked":[]}"#;
    let (rc, out) = r.mend_fenced("mender", facts, "test-a.sh", &format!("sp-a:{T1}:{T2}"));
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("the Concierge was not told"), "{out}");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Mended);
    let attempts = tsd::alarm::read(&r.mail.0.path().join("run"));
    let kept = attempts[0].message.as_ref().expect("the unsent message");
    assert_eq!(
        (kept.mailbox.as_str(), kept.kind.as_str()),
        ("concierge", "note")
    );
    assert!(kept.body.contains("gate/src/lib.rs"), "{}", kept.body);
}

#[test_id(t77bprn)]
#[test]
fn a_mend_is_answered_with_the_pass_and_suite_that_moved_the_tip() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.fail("test-b.sh");
    r.pickup("test-a.sh", "600");
    assert_eq!(
        r.mend("test-a.sh", &format!("sp-a:{T1}:{T2}")),
        (0, "MENDED".into())
    );
    r.pickup("test-b.sh", "600");
    let t3 = "c".repeat(T2.len());
    assert_eq!(
        r.mend("test-b.sh", &format!("sp-a:{T2}:{t3}")),
        (0, "MENDED".into())
    );
    let reply = r.ok(&["mending", "moves", "--batch", "b-1", "--beads", "sp-a,sp-x"]);
    let v: serde_json::Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(v["sp-a"]["cut"], T1, "{reply}");
    assert_eq!(v["sp-a"]["tip"], t3.as_str(), "{reply}");
    assert_eq!(v["sp-a"]["suite"], "test-b.sh", "{reply}");
    assert!(v["sp-a"]["pass"].is_u64() && v["sp-x"].is_null(), "{reply}");
    let other = r.ok(&["mending", "moves", "--batch", "b-2", "--beads", "sp-a"]);
    assert_eq!(other, r#"{"sp-a":null}"#);
}

#[test_id(ty3ae5s)]
#[test]
fn a_mend_recorded_in_one_batch_is_not_the_tip_of_another() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "600");
    assert_eq!(
        r.mend("test-a.sh", &format!("sp-a:{T1}:{T2}")),
        (0, "MENDED".into())
    );
    assert_eq!(
        r.ok(&["mending", "tips", "--batch", "b-2", "--beads", "sp-a"]),
        r#"{"sp-a":null}"#
    );
    assert_eq!(
        r.ok(&["mending", "tips", "--batch", "b-1", "--beads", "sp-a"]),
        format!(r#"{{"sp-a":"{T2}"}}"#)
    );
    assert_eq!(r.lc(&["mending", "tips", "--beads", "sp-a"]).0, 2);
}

#[test_id(t44qpjg)]
#[test]
fn a_mend_built_on_the_round_tip_is_not_stale_against_another_batchs_mend() {
    let r = Rig::new();
    r.suites();
    r.mend_of_another_batch("sp-a", T1, "3333333333333333333333333333333333333333");
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "600");
    assert_eq!(
        r.mend("test-a.sh", &format!("sp-a:{T1}:{T2}")),
        (0, "MENDED".into())
    );
}

#[test_id(tzvd959)]
#[test]
fn an_overdue_mend_expires_on_sweep_and_a_waiting_failure_of_an_ended_round_is_returned() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.fail("test-b.sh");
    r.pickup("test-a.sh", "0");
    assert_eq!(r.ok(&["mending", "sweep", "--actor", "sweeper"]), "1");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Returned);
    assert_eq!(
        r.ok(&["mending", "close-ended", "--actor", "concierge"]),
        "0",
        "the round is live"
    );
    let v = r.round_version();
    r.event(
        "batch",
        "b-1",
        "CI_RUNNING",
        v,
        r#"{"Abandon":{"reason":"stopped"}}"#,
    );
    assert_eq!(
        r.ok(&["mending", "close-ended", "--actor", "concierge"]),
        "1"
    );
    assert_eq!(r.row_state("test-b.sh"), MendingState::Returned);
    let listed: serde_json::Value =
        serde_json::from_str(&r.ok(&["mending", "list", "--batch", "b-1"])).unwrap();
    let states: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["RETURNED", "RETURNED"]);
}

#[test_id(thies77)]
#[test]
fn what_list_prints_loads_as_mending_rows_in_every_state() {
    use MendingState::*;
    let r = Rig::new();
    let all = [
        Waiting,
        Mending,
        Mended,
        Environment,
        Flaky,
        Returned,
        Unsure,
        Unreached,
    ];
    for state in all {
        let mut m = MendingRecord::failed("b-1", 1, state.as_str(), 10);
        m.row.state = state;
        let key = keys::mending(&m.row.key());
        let req = Request::new(&format!("put-{}", state.as_str()), "t", "t");
        r.s.contract()
            .txn(
                &Txn::new().put(&key, Object::new(encode(&m).unwrap())),
                &req,
            )
            .unwrap();
    }
    let listed = |argv: &[&str]| {
        let rows: Vec<MendingRow> = serde_json::from_str(&r.ok(argv)).unwrap();
        let mut states: Vec<MendingState> = rows.iter().map(|row| row.state).collect();
        states.sort();
        states
    };
    assert_eq!(listed(&["mending", "list"]), all);
    assert_eq!(listed(&["mending", "list", "--batch", "b-1"]), all);
    assert_eq!(listed(&["mending", "list", "--live"]), [Waiting, Mending]);
}

#[test_id(ttnq2za)]
#[test]
fn a_sweep_reads_the_live_rows_through_the_state_index_not_every_row_ever() {
    use MendingState::{Mending, Returned, Waiting};
    let r = Rig::on(Counting::default());
    let put = |suite: &str, state: MendingState, deadline: i64| {
        let mut m = MendingRecord::failed("b-1", 1, suite, 10);
        m.row.state = state;
        m.row.deadline = Some(deadline);
        let key = keys::mending(&m.row.key());
        let req = Request::new(&format!("put-{suite}"), "t", "t");
        r.s.contract()
            .txn(
                &Txn::new().put(&key, Object::new(encode(&m).unwrap())),
                &req,
            )
            .unwrap();
    };
    for i in 0..300 {
        put(
            &format!("old-{i}.sh"),
            if i % 2 == 0 {
                Returned
            } else {
                MendingState::Mended
            },
            5,
        );
    }
    put("late.sh", Mending, AT - 10);
    put("early.sh", Mending, AT + 10);
    put("waiting.sh", Waiting, AT - 10);
    r.s.contract().backend().take();
    assert_eq!(r.ok(&["mending", "sweep", "--actor", "sweeper"]), "1");
    assert_eq!(
        r.s.mending("b-1", 1, "late.sh").unwrap().unwrap().row.state,
        Returned
    );
    let reads = r.s.contract().backend().take();
    let under = |k: &str| {
        reads
            .iter()
            .filter(|(kind, p, _)| *kind == k && p.starts_with(keys::MENDINGS))
            .count()
    };
    assert_eq!(under("range"), 0, "no scan of mendings/: {reads:?}");
    assert!(under("range_in_state") >= 2, "{reads:?}");
    let gets = reads.iter().filter(|(k, _, _)| *k == "get").count();
    assert!(gets <= 6, "{gets} point reads for 3 live rows: {reads:?}");
    r.s.contract().backend().take();
    r.ok(&["mending", "sweep", "--actor", "sweeper"]);
    r.ok(&["mending", "close-ended", "--actor", "concierge"]);
    let reads = r.s.contract().backend().take();
    let ranged = reads
        .iter()
        .filter(|(k, p, _)| *k == "range" && p.starts_with(keys::MENDINGS))
        .count();
    assert_eq!(
        ranged, 0,
        "no scan of mendings/ on the sweep and close-ended paths: {reads:?}"
    );
}

fn hand_facts(evidence_tip: &str) -> String {
    format!(
        r#"{{"changes":[],"member_files":[],"required_checks":[],"checked":[],"hand":{{"reason":"hand-built fix","evidence":"npm test 101/0","evidence_tip":"{evidence_tip}"}}}}"#
    )
}

#[test_id(tmf4cp9)]
#[test]
fn a_concierge_hand_mends_a_waiting_failure_with_provenance_and_the_next_certify_carries_the_tip() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Waiting);
    let hand = hand_facts(T2);
    assert_eq!(
        r.mend_as("concierge", &hand, "test-a.sh", &format!("sp-a:{T1}:{T2}")),
        (0, "MENDED".into())
    );
    assert_eq!(r.row_state("test-a.sh"), MendingState::Mended);
    assert_eq!(
        r.ok(&["mending", "tips", "--batch", "b-1", "--beads", "sp-a"]),
        format!(r#"{{"sp-a":"{T2}"}}"#)
    );
}

#[test_id(tmrm10x)]
#[test]
fn a_hand_mend_without_provenance_is_refused_and_leaves_the_failure_waiting() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    let members = format!("sp-a:{T1}:{T2}");
    let blank = hand_facts("");
    let elsewhere = hand_facts(T1);
    for (facts, why) in [
        (FACTS, "no provenance"),
        (blank.as_str(), "no evidence tip"),
        (elsewhere.as_str(), "evidence tip not the mended tip"),
    ] {
        for actor in ["concierge", "operator"] {
            let (rc, out) = r.mend_as(actor, facts, "test-a.sh", &members);
            assert_eq!(rc, 3, "{actor} {why}: {out}");
            assert!(out.contains("MendRefused"), "{actor} {why}: {out}");
            assert_eq!(
                r.row_state("test-a.sh"),
                MendingState::Waiting,
                "{actor} {why}"
            );
        }
    }
    let (rc, _) = r.mend_as("dwarf-x", &hand_facts(T2), "test-a.sh", &members);
    assert_eq!(rc, 3, "provenance does not make a stranger the concierge");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Waiting);
}

#[test_id(tqvgsef)]
#[test]
fn a_resolution_is_a_pass_0_mend_the_round_reads_as_the_beads_tip_and_a_repeat_changes_nothing() {
    let r = Rig::new();
    r.suites();
    let resolve = || {
        r.ok(&[
            "mending", "resolved", "b-1", "--bead", "sp-a", "--from", T1, "--to", T2, "--actor",
            "queue",
        ])
    };
    assert_eq!(resolve(), "RESOLVED");
    assert_eq!(
        r.ok(&["mending", "tips", "--batch", "b-1", "--beads", "sp-a"]),
        format!(r#"{{"sp-a":"{T2}"}}"#)
    );
    assert_eq!(resolve(), "UNCHANGED");
    let moves = r.s.mends_of("sp-a").unwrap();
    assert_eq!(moves.len(), 1);
    assert_eq!((moves[0].pass, moves[0].suite.as_str()), (0, "merge:sp-a"));
    assert!(
        r.s.mending("b-1", 0, "merge:sp-a").unwrap().is_none(),
        "no failure row stands behind it"
    );
}

#[test_id(tlgg15u)]
#[test]
fn a_merge_hold_opens_a_waiting_pass_0_row_a_mender_can_take_and_a_repeat_changes_nothing() {
    let r = Rig::new();
    r.suites();
    let hold = || {
        r.lc(&[
            "mending", "hold", "b-1", "--bead", "sp-a", "--actor", "queue",
        ])
    };
    assert_eq!(hold(), (0, "HELD".into()));
    assert_eq!(hold(), (0, "UNCHANGED".into()));
    assert_eq!(r.row_state_at(0, "merge:sp-a"), MendingState::Waiting);
    r.ok(&[
        "mending",
        "pickup",
        "b-1",
        "--pass",
        "0",
        "--suite",
        "merge:sp-a",
        "--deadline-secs",
        "300",
        "--actor",
        "mender",
    ]);
    assert_eq!(r.row_state_at(0, "merge:sp-a"), MendingState::Mending);
    let (rc, out) = r.lc(&[
        "mending",
        "hold",
        "no-such-batch",
        "--bead",
        "sp-a",
        "--actor",
        "queue",
    ]);
    assert_ne!(rc, 0, "{out}");
}

impl Rig {
    fn carry(&self, suite: &str, members: &str) -> (i32, String) {
        self.lc(&[
            "mending",
            "carry",
            "b-1",
            "--pass",
            "1",
            "--suite",
            suite,
            "--members",
            members,
            "--actor",
            "batcher",
        ])
    }

    /// `suite` picked up with no time left, then swept.
    fn expired(&self, suite: &str) {
        self.fail(suite);
        self.pickup(suite, "0");
        self.ok(&["mending", "sweep", "--actor", "batcher"]);
    }

    fn tip_of_sp_a(&self) -> String {
        self.ok(&["mending", "tips", "--batch", "b-1", "--beads", "sp-a"])
    }
}

#[test_id(tizzu74)]
#[test]
fn an_expired_rows_branch_move_is_the_rounds_tip_while_the_row_stays_returned() {
    let r = Rig::new();
    r.suites();
    r.expired("test-a.sh");
    let members = format!("sp-a:{T1}:{T2}");
    assert_eq!(r.carry("test-a.sh", &members), (0, "CARRIED".into()));
    assert_eq!(r.row_state("test-a.sh"), MendingState::Returned);
    assert_eq!(r.tip_of_sp_a(), format!(r#"{{"sp-a":"{T2}"}}"#));
    assert_eq!(r.carry("test-a.sh", &members), (0, "UNCHANGED".into()));
    let moves = r.s.mends_of("sp-a").unwrap();
    assert_eq!(moves.len(), 1);
    assert_eq!(
        (
            moves[0].pass,
            moves[0].suite.as_str(),
            moves[0].tip.as_str()
        ),
        (1, "test-a.sh", T2)
    );
    let why = moves[0].diagnosis.as_deref().unwrap();
    assert!(
        why.contains("expired mend") && why.contains("b-1 pass 1 test-a.sh") && why.contains(T2),
        "{why}"
    );
}

#[test_id(toxsp1a)]
#[test]
fn an_expired_row_settled_at_a_provisional_verdict_still_carries_a_branch_move_and_keeps_its_state()
{
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "0");
    r.ok(&[
        "mending",
        "event",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--kind",
        r#"{"Provisional":{"verdict":"Environment","diagnosis":"box"}}"#,
        "--actor",
        "mender",
    ]);
    r.ok(&["mending", "sweep", "--actor", "batcher"]);
    let members = format!("sp-a:{T1}:{T2}");
    assert_eq!(r.carry("test-a.sh", &members), (0, "CARRIED".into()));
    assert_eq!(r.row_state("test-a.sh"), MendingState::Environment);
    assert_eq!(r.tip_of_sp_a(), format!(r#"{{"sp-a":"{T2}"}}"#));
}

#[test_id(tldan14)]
#[test]
fn only_a_row_that_expired_can_carry_a_branch_move() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "600");
    let members = format!("sp-a:{T1}:{T2}");
    let live = r.carry("test-a.sh", &members);
    let e =
        r.s.contract()
            .get(&state_store::events_key(r.s.contract().head().unwrap()))
            .unwrap()
            .expect("the refusal's txn");
    let audited = e.value.data["evidence"].to_string();
    assert!(
        audited.contains("Carried") && !audited.contains("Mended"),
        "{audited}"
    );
    r.ok(&[
        "mending",
        "event",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--kind",
        r#"{"Return":{"at":0,"diagnosis":"no","members":[]}}"#,
        "--actor",
        "mender",
    ]);
    let returned = r.carry("test-a.sh", &members);
    for (rc, out) in [live, returned] {
        assert_eq!(rc, 3, "{out}");
    }
    assert_eq!(r.tip_of_sp_a(), r#"{"sp-a":null}"#);
}

#[test_id(tiksmse)]
#[test]
fn a_carry_is_held_to_the_mend_cap_and_to_the_tip_the_round_last_recorded() {
    let r = Rig::new();
    r.suites();
    r.expired("test-a.sh");
    let t3 = "3333333333333333333333333333333333333333";
    assert_eq!(r.carry("test-a.sh", &format!("sp-a:{T1}:{T2}")).0, 0);
    let (rc, out) = r.carry("test-a.sh", &format!("sp-a:{T1}:{t3}"));
    assert!(rc == 3 && out.contains("StaleTip"), "{rc} {out}");
    assert_eq!(r.carry("test-a.sh", &format!("sp-a:{T2}:{t3}")).0, 0);
    let (rc, out) = r.carry("test-a.sh", &format!("sp-a:{t3}:{T1}"));
    assert!(rc == 3 && out.contains("MendCap"), "{rc} {out}");
}

const CALLS: &str = "Mend a red suite.\nBatch: b-1\nPass: 1\nSuite: test-a.sh\n";

/// What `work test` sends from a mender's session, run as the service runs it.
fn reported(r: &Rig, now: i64, edge: &str, pid: &str) {
    let sent = [edge, "--pid", pid, "--start", "7", "--actor", "mender"].map(String::from);
    let argv = crate::work::compile_argv(CALLS, &sent).unwrap();
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let (rc, out) = r.lc_at(now, &argv);
    assert_eq!(rc, 0, "{argv:?}: {out}");
}

fn picked_300() -> Rig {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "300");
    r
}

fn listed_deadline(r: &Rig, now: i64) -> i64 {
    let (rc, out) = r.lc_at(now, &["mending", "list", "--batch", "b-1"]);
    assert_eq!(rc, 0, "{out}");
    let rows: serde_json::Value = serde_json::from_str(&out).unwrap();
    rows[0]["deadline"].as_i64().unwrap()
}

fn swept(r: &Rig, now: i64) -> String {
    let (rc, out) = r.lc_at(now, &["mending", "sweep", "--actor", "sweeper"]);
    assert_eq!(rc, 0, "{out}");
    out
}

#[test_id(tvzdult)]
#[test]
fn a_compile_work_test_reports_moves_the_deadline_the_sweep_and_the_list_read() {
    let r = picked_300();
    reported(&r, AT + 60, "begin", "41");
    assert_eq!(swept(&r, AT + 400), "0", "still compiling");
    assert_eq!(listed_deadline(&r, AT + 400), AT + 640);
    reported(&r, AT + 300, "end", "41");
    assert_eq!(swept(&r, AT + 500), "0");
    assert_eq!(listed_deadline(&r, AT + 500), AT + 540);
    assert_eq!(swept(&r, AT + 540), "1");
}

#[test_id(tyqgtkr)]
#[test]
fn a_compile_whose_reporter_ended_without_a_word_stops_moving_the_deadline() {
    let r = picked_300();
    reported(&r, AT + 10, "begin", "41");
    r.mail.1.borrow_mut().push(41);
    assert!(
        r.s.mending_overdue(AT + 100).unwrap(),
        "the service's own sweep looks at a running compile before any deadline comes"
    );
    assert_eq!(swept(&r, AT + 100), "0");
    assert_eq!(listed_deadline(&r, AT + 100), AT + 390);
    assert_eq!(listed_deadline(&r, AT + 380), AT + 390);
    assert_eq!(swept(&r, AT + 390), "1");
}

#[test_id(t4h0m3h)]
#[test]
fn a_process_that_is_not_a_running_work_test_cannot_stop_the_deadline() {
    let r = picked_300();
    r.mail.1.borrow_mut().push(41);
    for pid in ["1", "41"] {
        let sent = ["begin", "--pid", pid, "--start", "7", "--actor", "mender"].map(String::from);
        let argv = crate::work::compile_argv(CALLS, &sent).unwrap();
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let (rc, out) = r.lc_at(AT + 10, &argv);
        assert_eq!(rc, crate::REFUSED, "{pid}: {out}");
    }
    assert_eq!(swept(&r, AT + 300), "1");
}

#[test_id(t6ajkke)]
#[test]
fn a_compile_nobody_ends_stops_moving_the_deadline_at_the_hang_guard() {
    let r = picked_300();
    reported(&r, AT + 10, "begin", "41");
    assert_eq!(listed_deadline(&r, AT + 5_000), AT + 1_300);
    assert_eq!(swept(&r, AT + 1_300), "1");
}

fn reported_check(r: &Rig, now: i64, edge: &[&str]) {
    let sent: Vec<String> = edge
        .iter()
        .chain(&["--pid", "41", "--start", "7", "--actor", "mender"])
        .map(|s| s.to_string())
        .collect();
    let argv = crate::work::compile_argv(CALLS, &sent).unwrap();
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    let (rc, out) = r.lc_at(now, &argv);
    assert_eq!(rc, 0, "{argv:?}: {out}");
}

fn checked_runs(r: &Rig) -> serde_json::Value {
    let (rc, out) = r.lc_at(AT + 9_000, &["mending", "list", "--batch", "b-1"]);
    assert_eq!(rc, 0, "{out}");
    let rows: serde_json::Value = serde_json::from_str(&out).unwrap();
    rows[0]["checked"].clone()
}

#[test_id(tbtn7mk)]
#[test]
fn a_check_work_test_reports_is_held_to_its_own_bound_and_recorded_only_when_green() {
    let begin = [
        "begin",
        "--check",
        "--crates",
        "spira-config",
        "--head",
        "abc",
    ];
    let r = picked_300();
    reported_check(&r, AT + 10, &begin);
    assert_eq!(listed_deadline(&r, AT + 5_000), AT + 2_300);
    reported_check(&r, AT + 400, &["end", "--green"]);
    assert_eq!(listed_deadline(&r, AT + 5_000), AT + 690);
    assert_eq!(
        checked_runs(&r),
        serde_json::json!([{"crates": ["spira-config"], "head": "abc"}])
    );

    let r = picked_300();
    reported_check(&r, AT + 10, &begin);
    reported_check(&r, AT + 400, &["end"]);
    assert!(checked_runs(&r).is_null(), "a red run is no record");
}

#[test_id(t9sugg2)]
#[test]
fn only_work_test_reports_a_compile() {
    let r = picked_300();
    let (rc, out) = r.lc(&[
        "mending",
        "event",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--kind",
        r#"{"CompileStarted":{"at":0,"by":{"pid":1,"start":1},"bound_s":9}}"#,
        "--actor",
        "mender",
    ]);
    assert_eq!(rc, crate::REFUSED, "{out}");
    let sent = ["begin", "--pid", "1", "--start", "1", "--actor", "builder"].map(String::from);
    assert!(crate::work::compile_argv(CALLS, &sent).is_err());
}

fn bead_row(r: &Rig, id: &str) -> lifecycle::bead::LifecycleRow {
    let key = keys::lifecycle(id);
    let item = r.s.contract().get(&key).unwrap().unwrap();
    crate::control::records::decode::<crate::control::records::LifecycleRecord>(&key, &item.value)
        .unwrap()
        .row
}

fn offered(r: &Rig, id: &str) -> bool {
    r.ok(&["list", "--state", "READY,REWORK"])
        .lines()
        .any(|l| l.contains(id))
}

/// A round with one failure on test-a.sh, a mender bead sp-m bound to it and READY, as when the
/// session that claimed it was lost.
fn bound() -> Rig {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.ok(&["create-bead", "sp-m", "--repo", "spira", "--ready"]);
    r.ok(&[
        "mending",
        "bind",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--bead",
        "sp-m",
        "--actor",
        "queue",
    ]);
    r
}

#[test_id(tw7ol0c)]
#[test]
fn an_expired_failure_retires_its_ready_mender_item_with_the_expiry_as_its_reason() {
    let r = bound();
    r.pickup("test-a.sh", "0");
    assert!(offered(&r, "sp-m"));
    assert_eq!(r.ok(&["mending", "sweep", "--actor", "sweeper"]), "1");
    let row = bead_row(&r, "sp-m");
    assert_eq!(row.state, lifecycle::bead::BeadState::Dropped);
    assert!(
        row.reason
            .as_deref()
            .unwrap()
            .starts_with("mender expired at"),
        "{row:?}"
    );
    assert!(!offered(&r, "sp-m"));
}

#[test_id(ttmjfji)]
#[test]
fn a_swept_overdue_row_settles_at_its_provisional_verdict_and_retires_its_item_naming_it() {
    let r = bound();
    r.pickup("test-a.sh", "0");
    r.ok(&[
        "mending",
        "event",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--kind",
        r#"{"Provisional":{"verdict":"Flaky","diagnosis":"leaning flaky"}}"#,
        "--actor",
        "mender",
    ]);
    assert_eq!(r.ok(&["mending", "sweep", "--actor", "sweeper"]), "1");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Flaky);
    let row = bead_row(&r, "sp-m");
    assert_eq!(row.state, lifecycle::bead::BeadState::Dropped);
    let why = row.reason.as_deref().unwrap();
    assert!(
        why.contains("settled at its deadline on the mender's provisional flaky")
            && why.contains("leaning flaky"),
        "{why}"
    );
    assert!(!offered(&r, "sp-m"));
}

#[test_id(t8ovozt)]
#[test]
fn a_failure_closed_with_its_batch_retires_its_mender_item() {
    let r = bound();
    let v = r.round_version();
    r.event(
        "batch",
        "b-1",
        "CI_RUNNING",
        v,
        r#"{"Abandon":{"reason":"stopped"}}"#,
    );
    r.ok(&["mending", "close-ended", "--actor", "concierge"]);
    let row = bead_row(&r, "sp-m");
    assert_eq!(row.state, lifecycle::bead::BeadState::Dropped);
    assert!(
        row.reason.as_deref().unwrap().contains("batch closed"),
        "{row:?}"
    );
    assert!(!offered(&r, "sp-m"));
}

#[test_id(txfkv51)]
#[test]
fn a_menders_own_return_retires_its_item() {
    let r = bound();
    r.pickup("test-a.sh", "600");
    r.ok(&[
        "mending",
        "event",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--kind",
        r#"{"Return":{"at":0,"diagnosis":"sp-a breaks it","members":["sp-a"]}}"#,
        "--actor",
        "mender",
    ]);
    let row = bead_row(&r, "sp-m");
    assert_eq!(row.state, lifecycle::bead::BeadState::Dropped);
    assert!(
        row.reason.as_deref().unwrap().contains("sp-a breaks it"),
        "{row:?}"
    );
    assert!(!offered(&r, "sp-m"));
}

#[test_id(tojojiu)]
#[test]
fn a_listed_failure_names_the_item_bound_to_mend_it() {
    let r = bound();
    let listed: serde_json::Value =
        serde_json::from_str(&r.ok(&["mending", "list", "--live"])).unwrap();
    assert_eq!(listed[0]["mender"], "sp-m");
}

#[test_id(tbrz02t)]
#[test]
fn a_binding_made_after_the_failure_ended_retires_the_item_at_once() {
    let r = Rig::new();
    r.suites();
    r.fail("test-a.sh");
    r.pickup("test-a.sh", "0");
    r.ok(&["mending", "sweep", "--actor", "sweeper"]);
    r.ok(&["create-bead", "sp-m", "--repo", "spira", "--ready"]);
    r.ok(&[
        "mending",
        "bind",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--bead",
        "sp-m",
        "--actor",
        "queue",
    ]);
    assert_eq!(
        bead_row(&r, "sp-m").state,
        lifecycle::bead::BeadState::Dropped
    );
}

#[test_id(tkhlltu)]
#[test]
fn a_still_mending_failure_keeps_its_ready_item_and_a_second_session_reaches_it() {
    let r = bound();
    r.pickup("test-a.sh", "600");
    assert_eq!(
        bead_row(&r, "sp-m").state,
        lifecycle::bead::BeadState::Ready
    );
    assert_eq!(r.ok(&["mending", "sweep", "--actor", "sweeper"]), "0");
    assert!(offered(&r, "sp-m"));
    assert_eq!(r.row_state("test-a.sh"), MendingState::Mending);
    r.ok(&[
        "mending",
        "event",
        "b-1",
        "--pass",
        "1",
        "--suite",
        "test-a.sh",
        "--kind",
        r#"{"TriageEnded":{"at":0}}"#,
        "--actor",
        "mender",
    ]);
}

/// A session claims the mender item `sp-m` and ends before any verdict, as one that dies in
/// set-up does.
fn claimed_and_lost(r: &Rig) {
    let claim = r#"{"Claim":{"holder":"dwarf-m","lease_until":1767229200}}"#;
    let row = bead_row(r, "sp-m");
    r.event("bead", "sp-m", "READY", row.version, claim);
    let row = bead_row(r, "sp-m");
    r.event("bead", "sp-m", "WORKING", row.version, r#""Release""#);
}

#[test_id(tgqqiuk)]
#[test]
fn a_mender_that_dies_in_set_up_is_replaced_once_and_the_second_death_settles_unsure() {
    let r = bound();
    claimed_and_lost(&r);
    assert_eq!(r.row_state("test-a.sh"), MendingState::Waiting);
    assert!(offered(&r, "sp-m"), "one replacement can claim it at once");
    claimed_and_lost(&r);
    assert_eq!(r.row_state("test-a.sh"), MendingState::Unsure);
    assert_eq!(
        bead_row(&r, "sp-m").state,
        lifecycle::bead::BeadState::Dropped
    );
    assert!(!offered(&r, "sp-m"), "no third session");
}

#[test_id(t4aofis)]
#[test]
fn a_mender_that_dies_after_its_pickup_leaves_a_row_its_replacement_can_pick_up() {
    let r = bound();
    let claim = r#"{"Claim":{"holder":"dwarf-m","lease_until":1767229200}}"#;
    r.event("bead", "sp-m", "READY", 0, claim);
    r.pickup("test-a.sh", "600");
    r.event("bead", "sp-m", "WORKING", 1, r#""HolderDead""#);
    assert_eq!(r.row_state("test-a.sh"), MendingState::Waiting);
    r.pickup("test-a.sh", "600");
    assert_eq!(r.row_state("test-a.sh"), MendingState::Mending);
}

#[test_id(t85t3d9)]
#[test]
fn a_mender_item_dropped_under_its_session_settles_the_open_failure_unsure() {
    let r = bound();
    let claim = r#"{"Claim":{"holder":"dwarf-m","lease_until":1767229200}}"#;
    r.event("bead", "sp-m", "READY", 0, claim);
    r.event(
        "bead",
        "sp-m",
        "WORKING",
        1,
        r#"{"Drop":{"reason":"closed-no-branch"}}"#,
    );
    assert_eq!(r.row_state("test-a.sh"), MendingState::Unsure);
}
