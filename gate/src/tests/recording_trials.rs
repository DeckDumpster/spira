//! Full trials through the engine against the disposable lifecycle: what the gate says of the
//! lifecycle's holding its verdict, apart from the verdict.

use super::*;
use crate::lc_fixture::{LcFixture, Reply};
use lifecycle::bead::BeadState;
use serde_json::{json, Value};

const T2: &str = "2222222222222222222222222222222222222222";

fn green(lc: LcFixture) -> Fake {
    let f = Fake::new();
    f.put_var("SPIRA_GATE_BEAD", "sp-a");
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (0, "test-a.sh ok".into()));
    f.runs.borrow_mut().insert(BASE.into(), (0, String::new()));
    *f.lifecycle.borrow_mut() = Some(lc);
    f
}

fn red(lc: LcFixture) -> Fake {
    let f = green(lc);
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (1, "test-a.sh ok\ntest-b.sh RED".into()));
    f.runs
        .borrow_mut()
        .insert(BASE.into(), (0, "test-a.sh ok\ntest-b.sh ok".into()));
    f
}

fn submitted_at(tip: &str) -> LcFixture {
    LcFixture::with_row("sp-a", BeadState::Submitted, tip)
}

/// `gate status`'s `recording` and the payload's, which must agree.
fn recorded(f: &Fake) -> Value {
    let status = f
        .machine
        .borrow()
        .last()
        .expect("the run saved its record")
        .status_json(0);
    let published: Vec<Value> = f
        .published
        .borrow()
        .iter()
        .filter(|(t, _)| t == "gate/spira/sp-a")
        .map(|(_, p)| p["recording"].clone())
        .collect();
    assert_eq!(published.len(), 1, "one gate payload: {published:?}");
    assert_eq!(
        status["recording"], published[0],
        "status and payload agree"
    );
    assert_eq!(status["state"], "verdict");
    status["recording"].clone()
}

fn lc(f: &Fake) -> std::cell::Ref<'_, LcFixture> {
    std::cell::Ref::map(f.lifecycle.borrow(), |l| l.as_ref().unwrap())
}

#[test_id(t9b7pt6)]
#[test]
fn a_green_run_whose_row_holds_another_tip_says_refused_with_the_held_tip_and_stays_green() {
    let f = green(submitted_at(T2));
    assert_eq!(f.run(), PASS);
    let r = recorded(&f);
    assert_eq!(r["outcome"], "refused", "{r}");
    assert_eq!((&r["held"], &r["tip"]), (&json!(T2), &json!(BR)));
    assert!(r["evidence"].as_str().unwrap().contains(T2), "{r}");
    assert_eq!(lc(&f).state(), Some(("SUBMITTED".into(), T2.into(), None)));
    assert!(lc(&f).transitions().is_empty());
    let log = f.appended.borrow().join("");
    assert!(
        log.contains("tip-mismatch")
            && log.contains(&format!("held={T2}"))
            && log.contains(&format!("tested={BR}")),
        "{log}"
    );
}

#[test_id(tmkourj)]
#[test]
fn an_unreachable_lifecycle_is_unavailable_with_its_line_and_no_write_follows_the_failed_read() {
    let f = green(submitted_at(BR).unreachable());
    assert_eq!(f.run(), PASS);
    let r = recorded(&f);
    assert_eq!(r["outcome"], "unavailable", "{r}");
    assert!(
        r["evidence"].as_str().unwrap().contains("unreachable"),
        "{r}"
    );
    assert_eq!((lc(&f).certify_calls(), lc(&f).row_reads()), (1, 1));
    assert!(lc(&f).transitions().is_empty());
}

#[test_id(t41xzet)]
#[test]
fn a_reply_dropped_after_the_write_applied_reads_the_row_and_says_already_applied() {
    let f = green(submitted_at(BR).replies(&[Reply::DropAfterApplying]));
    assert_eq!(f.run(), PASS);
    assert_eq!(recorded(&f)["outcome"], "already-applied");
    assert_eq!(lc(&f).transitions().len(), 1, "{:?}", lc(&f).transitions());
    assert!(lc(&f).transitions()[0].contains("GatePass"));
    assert_eq!(lc(&f).certify_calls(), 1);
}

#[test_id(ts72aaa)]
#[test]
fn a_call_dropped_before_the_write_applied_reads_the_row_and_writes_once_more() {
    let f = green(submitted_at(BR).replies(&[Reply::DropBeforeApplying]));
    assert_eq!(f.run(), PASS);
    assert_eq!(recorded(&f)["outcome"], "applied");
    assert_eq!(
        lc(&f).state().map(|s| (s.0, s.1)),
        Some(("CERTIFIED".into(), BR.into()))
    );
    assert_eq!(lc(&f).transitions().len(), 1);
    assert_eq!((lc(&f).certify_calls(), lc(&f).row_reads()), (2, 1));
}

#[test_id(tit3oxr)]
#[test]
fn a_late_pass_for_a_tip_a_certified_row_replaced_is_refused_answered_or_dropped() {
    for replies in [vec![], vec![Reply::DropAfterApplying]] {
        let f = green(submitted_at(T2).certified("keyT2").replies(&replies));
        assert_eq!(f.run(), PASS, "{replies:?}");
        let r = recorded(&f);
        assert_eq!(
            (&r["outcome"], &r["held"]),
            (&json!("refused"), &json!(T2)),
            "{replies:?}"
        );
        assert_eq!(
            lc(&f).state(),
            Some(("CERTIFIED".into(), T2.into(), Some("keyT2".into())))
        );
        assert!(lc(&f).transitions().is_empty(), "{replies:?}");
    }
}

#[test_id(tw7qnyf)]
#[test]
fn a_late_pass_for_a_tip_a_submitted_row_replaced_is_refused_when_its_reply_is_dropped() {
    let f = green(submitted_at(T2).replies(&[Reply::DropAfterApplying]));
    assert_eq!(f.run(), PASS);
    let r = recorded(&f);
    assert_eq!((&r["outcome"], &r["held"]), (&json!("refused"), &json!(T2)));
    assert!(lc(&f).transitions().is_empty());
    assert_eq!(
        lc(&f).certify_calls(),
        1,
        "a refusal read back is not written again"
    );
}

#[test_id(tces111)]
#[test]
fn a_no_lifecycle_row_answer_is_refused_without_a_second_call() {
    let f = green(LcFixture::without_row());
    assert_eq!(f.run(), PASS);
    let r = recorded(&f);
    assert_eq!(
        (&r["outcome"], &r["cause"]),
        (&json!("refused"), &json!("no-row")),
        "{r}"
    );
    assert_eq!((lc(&f).certify_calls(), lc(&f).row_reads()), (1, 0));
    assert!(lc(&f).transitions().is_empty());
}

#[test_id(tejqy84)]
#[test]
fn an_applied_pass_says_applied_and_a_refused_red_keeps_its_fail_verdict() {
    let f = green(submitted_at(BR));
    assert_eq!(f.run(), PASS);
    assert_eq!(recorded(&f)["outcome"], "applied");

    let f = red(submitted_at(T2));
    assert_eq!(f.run(), FAIL);
    let r = recorded(&f);
    assert_eq!((&r["outcome"], &r["held"]), (&json!("refused"), &json!(T2)));
    let status = f.machine.borrow().last().unwrap().status_json(0);
    assert!(
        status["reason"].as_str().unwrap().starts_with("FAIL"),
        "{status}"
    );
}

#[test_id(t2vfr37)]
#[test]
fn a_run_with_no_bead_or_no_tip_calls_the_lifecycle_not_at_all_and_says_why() {
    let f = green(submitted_at(BR));
    f.ctx
        .borrow_mut()
        .as_mut()
        .unwrap()
        .vars
        .remove("SPIRA_GATE_BEAD");
    assert_eq!(f.run(), PASS);
    let status = f.machine.borrow().last().unwrap().status_json(0);
    assert_eq!(status["recording"]["outcome"], "not-attempted");
    assert_eq!(status["recording"]["why"], "no bead");
    assert!(f
        .published
        .borrow()
        .iter()
        .all(|(t, _)| !t.starts_with("gate/")));

    let f = green(submitted_at(BR));
    f.objects
        .borrow_mut()
        .insert(format!("{BR}^{{commit}}"), String::new());
    assert_eq!(f.run(), PASS);
    let r = recorded(&f);
    assert_eq!(
        (&r["outcome"], &r["why"]),
        (&json!("not-attempted"), &json!("no tip")),
        "{r}"
    );
    assert_eq!((lc(&f).certify_calls(), lc(&f).row_reads()), (0, 0));
}

#[test_id(tim0k07)]
#[test]
fn a_lost_reply_for_a_red_the_row_took_says_already_applied_and_a_lost_infra_is_written_once_more()
{
    let f = red(submitted_at(BR).replies(&[Reply::DropAfterApplying]));
    assert_eq!(f.run(), FAIL);
    assert_eq!(recorded(&f)["outcome"], "already-applied");
    assert_eq!(lc(&f).state().map(|s| s.0), Some("REWORK".into()));
    assert_eq!(lc(&f).transitions().len(), 1);

    let f = green(submitted_at(BR).replies(&[Reply::DropBeforeApplying]));
    f.runs
        .borrow_mut()
        .insert(MERGE_SHA.into(), (75, String::new()));
    assert_eq!(f.run(), NOVERDICT);
    assert_eq!(recorded(&f)["outcome"], "applied");
    assert_eq!((lc(&f).certify_calls(), lc(&f).transitions().len()), (2, 1));
}

#[test_id(tyz7e4z)]
#[test]
fn a_lost_reply_against_a_working_row_is_refused_as_a_normal_answer_would_be_with_nothing_written()
{
    let f = green(
        LcFixture::with_row("sp-a", BeadState::Working, BR).replies(&[Reply::DropBeforeApplying]),
    );
    assert_eq!(f.run(), PASS);
    let r = recorded(&f);
    assert_eq!(
        (&r["outcome"], &r["cause"]),
        (&json!("refused"), &json!("not-submitted")),
        "{r}"
    );
    assert!(lc(&f).transitions().is_empty());
    assert_eq!(lc(&f).certify_calls(), 1);
}

#[test_id(trd3f22)]
#[test]
fn a_red_of_a_run_no_newer_than_the_withdrawal_is_refused_and_never_cached() {
    let cached = |f: &Fake| {
        f.written
            .borrow()
            .iter()
            .any(|(p, _)| p.to_string_lossy().contains("verdicts/red/"))
    };
    let newer = red(submitted_at(BR).withdrawn(0));
    assert_eq!(newer.run(), FAIL);
    assert_eq!(recorded(&newer)["outcome"], "applied");
    assert!(cached(&newer), "the control: a new red is cached");

    let old = red(submitted_at(BR).withdrawn(i64::MAX));
    assert_eq!(old.run(), FAIL);
    let rec = recorded(&old);
    assert_eq!(
        (&rec["outcome"], &rec["cause"]),
        (&Value::from("refused"), &Value::from("withdrawn")),
        "{rec}"
    );
    assert!(!cached(&old));
    assert!(old
        .lifecycle
        .borrow()
        .as_ref()
        .unwrap()
        .transitions()
        .is_empty());
}
