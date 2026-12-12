//! A merge row read in the middle of a round, driven through the box's own `LiveOps` over a
//! scripted process port: what reaches `queue round eject` and what is recorded on the member.

use super::*;
use batcher_cut::gitport::{Call, Fake};
use spira_test_id::test_id;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Waiting;

impl drive::RoundRunner for Waiting {
    fn set_members(&mut self, _: &[Member]) {}
    fn set_base(&mut self, _: &str) {}
    fn start_main(&mut self, _: drive::MainKind, _: &[String]) -> Result<(), String> {
        Ok(())
    }
    fn poll_main(&mut self) -> Result<drive::MainPoll, String> {
        Err("the returned row is read before any poll".into())
    }
    fn stop_main(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn now(&self) -> u64 {
        0
    }
    fn wait(&mut self) {}
}

const ROW: &str = r#"[{"pass":0,"suite":"merge:sp-a","state":"RETURNED","diagnosis":"x.rs:4 turns on intent","returned":["sp-a"]}]"#;

fn lifecycle(c: &Call, state: &RefCell<&'static str>) -> String {
    match (c.args[0].as_str(), c.args[1].as_str()) {
        ("mending", "list") => ROW.to_string(),
        ("list", _) => r#"[{"batch_id":"b1","passes":[]}]"#.to_string(),
        ("show-batch", _) => r#"{"pass":0}"#.to_string(),
        ("show", _) => format!(
            r#"{{"bead":{{"bead_id":"sp-a","state":"{}","version":3,"tip":"sp-a-tip"}}}}"#,
            state.borrow()
        ),
        ("event", _) if c.line().contains("batch-conflict") => {
            *state.borrow_mut() = "REWORK";
            String::new()
        }
        _ => "[]".to_string(),
    }
}

struct Run {
    end: drive::RoundEnd,
    fake: Fake,
    state: Rc<RefCell<&'static str>>,
    run_dir: PathBuf,
    _dir: testkit::TempDir,
}

/// The returned merge row driven to the round's end, with `eject` as `queue round eject`'s answer.
fn run_round(eject: Result<String, String>) -> Run {
    run_round_failing(eject, |_| None)
}

/// As [`run_round`], with `fail` answering any call ahead of the usual script.
fn run_round_failing(
    eject: Result<String, String>,
    fail: fn(&Call) -> Option<Result<String, String>>,
) -> Run {
    let dir = testkit::TempDir::new("unmerged-eject");
    let toml = spira_config::process::fixture_toml(dir.path(), &[]);
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(&toml.to_string_lossy())),
        ("SPIRA_RELEASE", Some(&dir.path().to_string_lossy())),
        (
            "SPIRA_HOME",
            Some(&testkit::manifest_dir().join("../spira").to_string_lossy()),
        ),
    ]);
    let state = Rc::new(RefCell::new("IN_DELIVERY"));
    let row = state.clone();
    let fake = Fake::install(move |c| {
        if let Some(answer) = fail(c) {
            return Some(answer);
        }
        Some(Ok(match c.program.as_str() {
            "spira-lc" => lifecycle(c, &row),
            "queue" if c.line().starts_with("round eject ") => return Some(eject.clone()),
            _ => String::new(),
        }))
    });
    let mut env = batcher_cut::io::lifecycle_tests_env(dir.path());
    env.lc_bin = Some("spira-lc".into());
    let repo = Repo {
        name: "r".into(),
        path: dir.path().to_path_buf(),
        base: "main".into(),
        forge: PathBuf::from("forge"),
        land: Land::Local,
    };
    let member = Member {
        id: "sp-a".into(),
        tip: "sp-a-tip".into(),
        title: String::new(),
        priority: None,
        express: false,
        base_fix: false,
        certified_at: 0,
        stack: BTreeMap::new(),
        blocked_by: vec![],
        provisional: false,
        entangled: vec![],
    };
    let mut ops = LiveOps {
        env: &env,
        repo: &repo,
        wt: dir.path(),
        start_sha: "base".into(),
        round_branch: "round".into(),
        evidence: dir.path().join("evidence").display().to_string(),
        pass: None,
        changed: BTreeMap::new(),
        own_commits: Default::default(),
        tips: BTreeMap::new(),
        first_red: None,
        batch: Some("b1"),
        pending: Default::default(),
        mended: false,
        send_back: None,
        mend_pass: Cell::new(0),
        lifted: Default::default(),
        returns_read: Default::default(),
        red_kept: None,
        round: "b1".into(),
    };
    let end = spira_config::process::with_fresh(|| {
        drive::attribute_round(&mut Waiting, &mut ops, &["test-a.sh".into()], vec![member])
    })
    .unwrap()
    .unwrap();

    Run {
        end,
        fake,
        state,
        run_dir: env.run.clone(),
        _dir: dir,
    }
}

#[test_id(t2m9lrt)]
#[test]
fn a_merge_row_returned_mid_round_is_ejected_with_no_suite_and_records_no_red() {
    let Run {
        end,
        fake,
        state,
        run_dir,
        _dir,
    } = run_round(Ok(String::new()));

    assert!(matches!(end, drive::RoundEnd::Emptied(_)), "{end:?}");
    let ejects: Vec<Call> = fake
        .calls_to("queue")
        .into_iter()
        .filter(|c| c.line().starts_with("round eject "))
        .collect();
    assert_eq!(ejects.len(), 1, "{:?}", fake.lines());
    let args = &ejects[0].args;
    assert!(
        !args.iter().any(|a| a == "--suites" || a.contains("merge:")),
        "{args:?}"
    );
    assert!(String::from_utf8_lossy(&ejects[0].stdin).contains("x.rs:4 turns on intent"));
    assert_eq!(*state.borrow(), "REWORK");
    assert!(!spira_config::red_tip_record::path(&run_dir, "r", "sp-a").exists());
    let recorded: Vec<String> = fake
        .calls_to("spira-lc")
        .iter()
        .map(Call::line)
        .filter(|l| l.starts_with("fact "))
        .collect();
    assert!(recorded.is_empty(), "no failing check: {recorded:?}");
}

#[test_id(tcm0k1a)]
#[test]
fn a_refused_unmerged_eject_ends_the_round_naming_member_round_and_refusal() {
    let Run { end, .. } = run_round(Err("--suites names gate\nsecond line".into()));

    let drive::RoundEnd::EjectRefused(why) = end else {
        panic!("{end:?}");
    };
    assert!(
        why.starts_with("eject of sp-a from b1 refused: queue round eject exited "),
        "{why}"
    );
    assert!(why.ends_with("--suites names gate\nsecond line"), "{why}");
}

#[test_id(t7zs3uv)]
#[test]
fn a_member_that_could_not_be_noted_or_sent_back_is_not_reported_as_a_refused_eject() {
    type Fail = fn(&Call) -> Option<Result<String, String>>;
    let note: Fail = |c| (c.program == "bash").then(|| Err("store down".into()));
    let send_back: Fail =
        |c| (c.args.first().is_some_and(|a| a == "event")).then(|| Err("store down".into()));
    for (fail, step) in [
        (note, "its note was not written"),
        (send_back, "it was not sent back"),
    ] {
        let Run { end, fake, .. } = run_round_failing(Ok(String::new()), fail);

        let drive::RoundEnd::EjectRefused(why) = end else {
            panic!("{end:?}");
        };
        let head = format!("eject of sp-a from b1 not issued: {step}: ");
        assert!(why.starts_with(&head), "{why}");
        assert!(why.contains("store down"), "{why}");
        assert!(!fake.lines().iter().any(|l| l.starts_with("round eject ")));
    }
}
