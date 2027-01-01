// A registered attempt whose completed result cannot be synced to Home is held pending and finished
// by the reconciler once the adapter answers: the store and the adapter are real, the unit is
// scripted away (its dwarf is gone), and the controller's repository is a real one.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use worker_host::attempts::Reconciled;

use crate::attempts::{rig, unanswered_why, Rig, SLOT};

const BEAD: &str = "sp-p1";
const BRANCH: &str = "spira/sp-p1";
const FAKE_TIP: &str = "1111111111111111111111111111111111111111";

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// The controller's repository and worktree on the item branch, a worker clone one commit ahead,
/// and the request dwarf wrote for the session.
struct Repos {
    repo: PathBuf,
    base: String,
    tip: String,
}

fn repos(rig: &Rig) -> Repos {
    let root = rig.run_dir().parent().unwrap().to_path_buf();
    let repo = root.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let wt = root.join("wt");
    git(
        &repo,
        &["worktree", "add", "-q", "-b", BRANCH, wt.to_str().unwrap()],
    );
    let worker = rig.adapter_dir().join("worker");
    std::fs::create_dir_all(&worker).unwrap();
    git(
        &root,
        &[
            "clone",
            "-q",
            repo.to_str().unwrap(),
            worker.join("wt").to_str().unwrap(),
        ],
    );
    git(&worker.join("wt"), &["checkout", "-q", "-B", BRANCH, &base]);
    std::fs::write(worker.join("wt").join("b.txt"), "b\n").unwrap();
    git(&worker.join("wt"), &["add", "."]);
    git(
        &worker.join("wt"),
        &["commit", "-q", "-m", "the session's work"],
    );
    let tip = git(&worker.join("wt"), &["rev-parse", "HEAD"]);
    let request = serde_json::json!({
        "worktree": wt, "repo": repo, "branch": BRANCH, "bead": BEAD, "commit": base,
        "store_address": root.join("door.sock"), "run_dir": rig.run_dir(),
    });
    std::fs::write(
        dwarf::executor::request_path(&rig.run_dir(), BEAD),
        request.to_string(),
    )
    .unwrap();
    Repos { repo, base, tip }
}

fn row(rig: &Rig) -> Value {
    rig.ok(&["show", BEAD])["bead"].clone()
}

fn holds(rig: &Rig) -> Vec<String> {
    serde_json::from_str(row(rig)["holds"].as_str().unwrap()).unwrap()
}

fn claim(rig: &Rig, attempt: &str, holder: &str) {
    claim_until(rig, attempt, holder, 4102444800);
}

fn claim_until(rig: &Rig, attempt: &str, holder: &str, lease_until: i64) {
    let version = row(rig)["version"].as_str().unwrap().to_string();
    let state = row(rig)["state"].as_str().unwrap().to_string();
    rig.ok(&[
        "event", "bead", BEAD, "--expect", &state, "--version", &version, "--actor", holder,
        "--kind",
        &format!(r#"{{"Claim":{{"holder":"{holder}@1.2","lease_until":{lease_until},"persona":"builder"}}}}"#),
        "--attempt", attempt,
    ]);
}

/// A claimed item whose attempt owes a completed result and whose dwarf is gone.
fn owed(rig: &Rig) -> String {
    owed_until(rig, 4102444800)
}

fn owed_until(rig: &Rig, lease_until: i64) -> String {
    rig.ok(&["create-bead", BEAD, "--repo", "spira", "--ready"]);
    let id = rig.on_executor(SLOT, "RUNNING");
    claim_until(rig, &id, "dwarf-x", lease_until);
    rig.ok(&["owed-attempt", &id]);
    rig.ok(&[
        "hold",
        BEAD,
        "result-owed",
        "a completed result is owed",
        "dwarf",
    ]);
    id
}

fn releases(rig: &Rig, id: &str) -> usize {
    rig.ok(&["attempt-audit", id])["audit"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["release"] == true)
        .count()
}

fn branch_tip(r: &Repos) -> String {
    git(&r.repo, &["rev-parse", BRANCH])
}

#[test_id(tw3q8dn)]
#[test]
fn a_result_that_cannot_sync_stays_pending_past_the_outage_and_is_imported_and_settled_once() {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.unit_ended(SLOT, 0);
    rig.adapter_says("running");
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    assert!(
        holds(&rig).contains(&"result-owed".to_string()),
        "{:?}",
        holds(&rig)
    );
    assert_eq!(row(&rig)["state"], "WORKING");

    rig.adapter_says("ended");
    rig.answer("sync-answer", "unreachable");
    rig.answer("tip-answer", &r.tip);
    for _ in 0..2 {
        let done = rig.pass();
        assert!(done.steps.is_empty(), "{done:?}");
        assert!(unanswered_why(&done, &id).contains("home unreachable"));
        let shown = rig.show(&id);
        assert_eq!(
            (shown["state"].as_str(), shown["tip"].as_str()),
            (Some("PENDING"), Some(r.tip.as_str()))
        );
        assert_eq!(shown["holds_slot"], true);
        assert_eq!(
            branch_tip(&r),
            r.base,
            "nothing is imported while sync is down"
        );
        assert_eq!(row(&rig)["state"], "WORKING");
        assert!(holds(&rig).contains(&"result-owed".to_string()));
    }

    rig.unanswer("sync-answer");
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "completed".to_string())],
        "{done:?}"
    );
    assert_eq!(
        branch_tip(&r),
        r.tip,
        "exactly the recorded tip is imported"
    );
    assert_eq!(rig.show(&id)["state"], "COMPLETED");
    assert_eq!(releases(&rig, &id), 1);
    assert!(!holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(releases(&rig, &id), 1);
}

#[test_id(tz5h1ve)]
#[test]
fn a_sync_that_states_invalid_output_settles_the_attempt_as_the_executors_failure_and_imports_nothing(
) {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.adapter_says("ended");
    rig.answer("tip-answer", &r.tip);
    rig.answer("sync-answer", "unreachable");
    rig.pass();
    assert_eq!(rig.show(&id)["state"], "PENDING");
    rig.answer("sync-answer", "invalid");
    let done = rig.pass();
    assert_eq!(done.steps, [(id.clone(), "failed".to_string())], "{done:?}");
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "FAILED", "{shown}");
    assert!(
        shown["outcome"].as_str().unwrap().contains("invalid"),
        "{shown}"
    );
    assert_eq!(row(&rig)["state"], "READY", "the item is released");
    assert!(holds(&rig).is_empty());
    assert_eq!(branch_tip(&r), r.base);
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(rig.pass(), Reconciled::default());
}

#[test_id(tb9k4xo)]
#[test]
fn a_tip_the_adapter_cannot_name_or_names_differently_imports_nothing_and_leaves_the_attempt_pending(
) {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.adapter_says("ended");
    let done = rig.pass();
    assert!(done.steps.is_empty());
    assert_eq!(rig.show(&id)["state"], "PENDING");
    assert_eq!(rig.show(&id)["tip"], Value::Null);
    assert_eq!(branch_tip(&r), r.base);

    rig.answer("tip-answer", &r.tip);
    rig.answer("sync-answer", "unreachable");
    rig.pass();
    assert_eq!(rig.show(&id)["tip"], r.tip.as_str());
    rig.unanswer("sync-answer");
    rig.answer("tip-answer", FAKE_TIP);
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    let why = unanswered_why(&done, &id);
    assert!(why.contains(FAKE_TIP) && why.contains(&r.tip), "{why}");
    assert_eq!(rig.show(&id)["tip"], r.tip.as_str());
    assert_eq!(branch_tip(&r), r.base);
    assert_eq!(rig.show(&id)["state"], "PENDING");
}

#[test_id(tj2m7cs)]
#[test]
fn an_attempt_whose_claim_passed_to_a_successor_settles_superseded_once_and_touches_nothing_of_the_successor(
) {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.adapter_says(&format!("ended:{id}"));
    rig.answer("tip-answer", &r.tip);
    rig.answer("sync-answer", "unreachable");
    rig.pass();
    assert_eq!(rig.show(&id)["state"], "PENDING");

    // The claim ends and a successor claims the item under a newer fence.
    rig.ok(&["unhold", BEAD, "result-owed", "operator"]);
    rig.ok(&["unclaim", BEAD, "dwarf-x@1.2"]);
    let next = rig.on_executor(crate::attempts::OTHER_SLOT, "RUNNING");
    claim(&rig, &next, "dwarf-y");
    let before = (
        row(&rig)["state"].clone(),
        row(&rig)["holder"].clone(),
        holds(&rig),
    );

    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "superseded".to_string())],
        "{done:?}"
    );
    assert_eq!(rig.show(&id)["state"], "SUPERSEDED");
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(
        branch_tip(&r),
        r.base,
        "a superseded attempt imports nothing"
    );
    assert_eq!(
        (
            row(&rig)["state"].clone(),
            row(&rig)["holder"].clone(),
            holds(&rig)
        ),
        before
    );
    assert_eq!(rig.show(&next)["state"], "RUNNING");
    assert_eq!(rig.show(&next)["holds_slot"], true);
    let again = rig.pass();
    assert!(again.steps.is_empty(), "{again:?}");
    assert!(
        again.unanswered.iter().all(|(a, _)| *a == next),
        "{again:?}"
    );
    assert_eq!(releases(&rig, &id), 1);
}

#[test_id(tr6u0fw)]
#[test]
fn a_pending_attempt_that_is_cancelled_settles_cancelled_lifts_its_hold_and_never_syncs() {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.adapter_says("ended");
    rig.answer("tip-answer", &r.tip);
    rig.answer("sync-answer", "unreachable");
    rig.pass();
    assert_eq!(rig.show(&id)["state"], "PENDING");
    rig.ok(&["cancel-attempt", &id]);
    rig.unanswer("sync-answer");
    let syncs = || {
        std::fs::read_to_string(rig.adapter_dir().join("verbs"))
            .unwrap_or_default()
            .lines()
            .filter(|v| *v == "sync")
            .count()
    };
    let before = syncs();
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "cancelled".to_string())],
        "{done:?}"
    );
    assert_eq!(syncs(), before, "a cancelled attempt syncs nothing");
    assert_eq!(rig.show(&id)["state"], "CANCELLED");
    assert!(!holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(branch_tip(&r), r.base);
    assert_eq!(releases(&rig, &id), 1);
}

#[test_id(tm1d5ya)]
#[test]
fn an_attempt_owed_no_result_whose_invocation_ended_settles_on_ended_as_before() {
    let rig = rig();
    rig.ok(&["create-bead", BEAD, "--repo", "spira", "--ready"]);
    let id = rig.on_executor(SLOT, "RUNNING");
    claim(&rig, &id, "dwarf-x");
    rig.adapter_says("ended");
    let done = rig.pass();
    assert_eq!(done.steps.len(), 1, "{done:?}");
    assert_ne!(rig.show(&id)["state"], "PENDING");
    assert!(holds(&rig).is_empty());
}

#[test_id(tn7x2gb)]
#[test]
fn an_owed_attempt_cancelled_while_its_session_ran_settles_cancelled_on_ended_and_is_never_pending()
{
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.ok(&["cancel-attempt", &id]);
    rig.adapter_says("ended");
    rig.answer("sync-answer", "unreachable");
    rig.answer("tip-answer", &r.tip);
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "cancelled".to_string())],
        "{done:?}"
    );
    assert_eq!(rig.show(&id)["state"], "CANCELLED");
    assert!(!holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(branch_tip(&r), r.base);
    assert_eq!(releases(&rig, &id), 1);
    assert!(
        !std::fs::read_to_string(rig.adapter_dir().join("verbs"))
            .unwrap_or_default()
            .lines()
            .any(|v| v == "sync" || v == "tip"),
        "a cancelled attempt asks nothing of the adapter's result"
    );
}

const SUBMIT: &str = r#"["work","sp-p1","submit","--tip","1111111111111111111111111111111111111111","--actor","builder"]"#;

#[test_id(t6d2xhr)]
#[test]
fn a_pass_leaves_a_synced_attempt_with_an_unapplied_ask_pending_and_never_lifts_its_hold() {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    rig.ok(&["synced-attempt", &id]);
    rig.unit_ended(SLOT, 0);
    rig.adapter_says("ended");
    rig.answer("tip-answer", &r.tip);
    for _ in 0..2 {
        let done = rig.pass();
        assert!(done.steps.is_empty(), "{done:?}");
        assert!(unanswered_why(&done, &id).contains("not yet applied"));
        let shown = rig.show(&id);
        assert_eq!(
            (shown["state"].as_str(), shown["synced"].as_bool()),
            (Some("PENDING"), Some(true)),
            "{shown}"
        );
        assert_eq!(shown["ask_unapplied"], true);
        assert_eq!(shown["holds_slot"], true);
        assert_eq!(row(&rig)["state"], "WORKING");
        assert!(holds(&rig).contains(&"result-owed".to_string()));
        assert_eq!(releases(&rig, &id), 0);
    }
}

#[test_id(tk7y3bn)]
#[test]
fn a_pass_that_syncs_a_result_with_an_unapplied_ask_imports_it_and_still_leaves_it_pending() {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    rig.unit_ended(SLOT, 0);
    rig.adapter_says("ended");
    rig.answer("tip-answer", &r.tip);
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    assert_eq!(branch_tip(&r), r.tip, "the recorded tip is imported");
    let shown = rig.show(&id);
    assert_eq!(
        (shown["state"].as_str(), shown["synced"].as_bool()),
        (Some("PENDING"), Some(true)),
        "{shown}"
    );
    assert!(holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(releases(&rig, &id), 0);
}

fn link(rig: &Rig, id: &str, wait_ms: u64) -> dwarf::executor::AttemptLink {
    dwarf::executor::AttemptLink {
        id: id.into(),
        lc: spira_store::lc_call::LcClient::socket(rig.store.socket())
            .within(std::time::Duration::from_secs(5)),
        ask_wait: std::time::Duration::from_millis(wait_ms),
    }
}

/// A scheduler's control socket that says every request would be run.
fn scheduler_running(dir: &Path) -> String {
    use std::io::{BufRead, Write};
    let path = dir.join("runtime.sock");
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            let _ = std::io::BufReader::new(&stream).read_line(&mut line);
            let doc = r#"{"halted":false,"tasks":[{"name":"broker.exec","mode":"act"}]}"#;
            let _ = (&stream)
                .write_all(format!("{{\"exit_code\":0,\"len\":{}}}\n{doc}", doc.len()).as_bytes());
        }
    });
    path.display().to_string()
}

fn asking_rig() -> (Rig, String, testkit::TempDir) {
    let dir = testkit::TempDir::new("pending-scheduler");
    let socket = scheduler_running(&dir);
    let rig = crate::attempts::rig_with(&[("SPIRA_RUNTIME_SOCKET", &socket)]);
    let id = owed(&rig);
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    rig.ok(&["synced-attempt", &id]);
    (rig, id, dir)
}

#[test_id(tf3a9ys)]
#[test]
fn an_ask_with_no_scheduler_answering_is_undecided_and_the_attempt_then_pends_with_the_ask_unapplied(
) {
    let rig = rig();
    let id = owed(&rig);
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    rig.ok(&["synced-attempt", &id]);
    let a = link(&rig, &id, 300);
    let end = a.settle_ask();
    assert!(
        matches!(&end, dwarf::executor::AskEnd::Undecided(why) if why.contains("not answering")),
        "{end:?}"
    );
    a.pending()
        .expect("a synced attempt with an unapplied ask pends");
    let shown = rig.show(&id);
    assert_eq!(
        (
            shown["state"].as_str(),
            shown["synced"].as_bool(),
            shown["ask_unapplied"].as_bool()
        ),
        (Some("PENDING"), Some(true), Some(true)),
        "{shown}"
    );
    assert_eq!(row(&rig)["state"], "WORKING");
    assert!(holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(shown["holds_slot"], true);
}

#[test_id(tn1c6ow)]
#[test]
fn a_request_nobody_runs_leaves_the_ask_queued_once_when_the_wait_ends() {
    let (rig, id, _scheduler) = asking_rig();
    let a = link(&rig, &id, 600);
    for _ in 0..2 {
        let end = a.settle_ask();
        assert!(
            matches!(&end, dwarf::executor::AskEnd::Undecided(why) if why.contains("wr-1")),
            "{end:?}"
        );
    }
    let queued = rig.ok(&["work-request", "list", "--state", "queued"]);
    assert_eq!(
        queued.as_array().unwrap().len(),
        1,
        "one request for the ask"
    );
    assert_eq!(rig.show(&id)["asks"][0]["receipt"], "wr-1");
}

#[test_id(tx8e4ju)]
#[test]
fn a_request_the_scheduler_finishes_applied_settles_the_ask_and_a_refused_one_settles_it_refused() {
    for (code, answer) in [("0", "applied"), ("3", "refused")] {
        let (rig, id, _scheduler) = asking_rig();
        let a = link(&rig, &id, 20_000);
        let end = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| a.settle_ask());
            let mut polls = 0;
            while rig
                .ok(&["work-request", "list", "--state", "queued"])
                .as_array()
                .is_none_or(|q| q.is_empty())
            {
                polls += 1;
                assert!(polls < 750, "the ask was never recorded");
                std::thread::sleep(std::time::Duration::from_millis(20)); // waits-on: the ask's request appearing in the queue; cap 750 polls
            }
            rig.ok(&["work-request", "take", "wr-1", "--actor", "spira-runtime"]);
            rig.ok(&[
                "work-request",
                "finish",
                "wr-1",
                "--code",
                code,
                "--answer",
                answer,
                "--stdin",
                "judged",
            ]);
            waiting.join().unwrap()
        });
        match answer {
            "applied" => assert_eq!(end, dwarf::executor::AskEnd::Applied),
            _ => assert!(matches!(end, dwarf::executor::AskEnd::Refused(t) if t == "judged")),
        }
        assert_eq!(rig.show(&id)["ask_unapplied"], false);
    }
}

fn gone(rig: &Rig, r: &Repos) {
    rig.unit_ended(SLOT, 0);
    rig.adapter_says("ended");
    rig.answer("tip-answer", &r.tip);
}

fn run_request(rig: &Rig, id: &str, code: &str, answer: &str) {
    rig.ok(&["work-request", "take", id, "--actor", "spira-runtime"]);
    rig.ok(&[
        "work-request",
        "finish",
        id,
        "--code",
        code,
        "--answer",
        answer,
        "--stdin",
        "judged",
    ]);
}

fn requests(rig: &Rig) -> usize {
    (1..=20)
        .filter(|n| rig.lc(&["work-request", "show", &format!("wr-{n}")]).0 == 0)
        .count()
}

#[test_id(tv4m2qk)]
#[test]
fn the_reconciler_sends_a_synced_attempts_ask_once_and_a_later_pass_settles_it_on_the_applied_answer(
) {
    let (rig, id, _scheduler) = asking_rig();
    let r = repos(&rig);
    gone(&rig, &r);
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    assert!(unanswered_why(&done, &id).contains("wr-1"), "{done:?}");
    assert_eq!(rig.show(&id)["asks"][0]["receipt"], "wr-1");
    for _ in 0..2 {
        rig.pass();
        assert_eq!(requests(&rig), 1, "a receipt is not an answer");
        assert_eq!(rig.show(&id)["state"], "PENDING");
        assert_eq!(row(&rig)["state"], "WORKING");
        assert!(holds(&rig).contains(&"result-owed".to_string()));
    }
    run_request(&rig, "wr-1", "0", "applied");
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "completed".to_string())],
        "{done:?}"
    );
    assert_eq!(rig.show(&id)["asks"][0]["state"], "Applied");
    assert!(!holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(requests(&rig), 1);
    assert_eq!(releases(&rig, &id), 1);
}

#[test_id(tg6r1pz)]
#[test]
fn a_refused_ask_settles_the_attempt_and_is_never_sent_again() {
    let (rig, id, _scheduler) = asking_rig();
    let r = repos(&rig);
    gone(&rig, &r);
    rig.pass();
    run_request(&rig, "wr-1", "3", "refused");
    let done = rig.pass();
    assert_eq!(done.steps.len(), 1, "{done:?}");
    assert_eq!(rig.show(&id)["asks"][0]["state"], "Refused");
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(requests(&rig), 1);
}

#[test_id(tj2d8wc)]
#[test]
fn a_known_invalid_sync_in_the_redrive_closes_the_unapplied_ask_refused_and_releases_the_item() {
    let rig = rig();
    let r = repos(&rig);
    let id = owed(&rig);
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    gone(&rig, &r);
    rig.answer("sync-answer", "invalid");
    let done = rig.pass();
    assert_eq!(done.steps, [(id.clone(), "failed".to_string())], "{done:?}");
    let shown = rig.show(&id);
    assert_eq!(shown["asks"][0]["state"], "Refused", "{shown}");
    assert_eq!(shown["ask_unapplied"], false);
    assert_eq!(shown["state"], "FAILED");
    assert_eq!(row(&rig)["state"], "READY");
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(requests(&rig), 0);
}

#[test_id(tq8s5ny)]
#[test]
fn a_cancelled_attempts_queued_ask_changes_nothing_when_the_scheduler_takes_it() {
    let (rig, id, _scheduler) = asking_rig();
    let r = repos(&rig);
    gone(&rig, &r);
    rig.pass();
    assert_eq!(requests(&rig), 1);
    rig.ok(&["cancel-attempt", &id]);
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "cancelled".to_string())],
        "{done:?}"
    );
    let (code, said) = rig.lc(&["work-request", "take", "wr-1", "--actor", "spira-runtime"]);
    assert_ne!(code, 0, "{said}");
    assert!(said.contains("stale"), "{said}");
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(requests(&rig), 1, "a cancelled attempt sends no ask again");
}

#[test_id(tm5c9ub)]
#[test]
fn a_second_submit_after_a_refused_ask_is_sent_once_by_the_redrive() {
    let (rig, id, _scheduler) = asking_rig();
    let r = repos(&rig);
    gone(&rig, &r);
    rig.pass();
    run_request(&rig, "wr-1", "3", "refused");
    assert_eq!(rig.ok(&["send-ask", &id])["state"], "refused");
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    assert_eq!(rig.show(&id)["asks"].as_array().unwrap().len(), 2);
    for _ in 0..3 {
        rig.pass();
    }
    assert_eq!(requests(&rig), 2, "one request for each ask");
    assert_eq!(rig.show(&id)["asks"][1]["receipt"], "wr-2");
    run_request(&rig, "wr-2", "0", "applied");
    let done = rig.pass();
    assert_eq!(done.steps.len(), 1, "{done:?}");
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(requests(&rig), 2);
}

/// A claim whose lease ended before any lock the store grants, so its lock is the floor.
const LAPSED_LEASE: i64 = 1;

fn asking_rig_until(lease_until: i64) -> (Rig, String, testkit::TempDir) {
    let dir = testkit::TempDir::new("pending-scheduler");
    let socket = scheduler_running(&dir);
    let rig = crate::attempts::rig_on_lock_clock(&[("SPIRA_RUNTIME_SOCKET", &socket)]);
    let id = owed_until(&rig, lease_until);
    rig.ok(&["ask-attempt", &id, "--argv-json", SUBMIT]);
    rig.ok(&["synced-attempt", &id]);
    (rig, id, dir)
}

/// Moves the store's lock clock past every lock held, then checks the claim has lapsed.
fn lapsed(rig: &Rig) {
    rig.store.lapse_locks();
    assert!(
        rig.ok(&["submit-observe", BEAD])["fence"].is_null(),
        "the claim lock is still live"
    );
}

/// What the scheduler does with a queued submit once Submit prepares: the preparation observes the
/// claim now held and applies the recorded tip under it.
fn submit_now(rig: &Rig, tip: &str, attempt: &str) -> (i32, Value) {
    let observed = rig.ok(&["submit-observe", BEAD]);
    assert!(
        !observed["fence"].is_null(),
        "Submit finds no live claim to prepare under: {observed}"
    );
    let prepared = serde_json::json!({
        "fence": observed["fence"], "record_rev": observed["record_rev"],
        "stack_depth": 0, "kept": {},
    });
    let (code, out) = rig.lc(&[
        "submit-prepared",
        BEAD,
        "--attempt",
        attempt,
        "--tip",
        tip,
        "--observed",
        &prepared.to_string(),
        "--actor",
        "builder",
    ]);
    (
        code,
        serde_json::from_str(&out).unwrap_or(Value::String(out)),
    )
}

#[test_id(tpxwl7q)]
#[test]
fn an_owed_result_outlasts_its_claim_lease_and_settles_through_the_original_attempt_once() {
    let (rig, id, _scheduler) = asking_rig_until(LAPSED_LEASE);
    let r = repos(&rig);
    lapsed(&rig);
    gone(&rig, &r);
    let done = rig.pass();
    assert!(done.steps.is_empty(), "{done:?}");
    assert_eq!(requests(&rig), 1);
    let (code, out) = submit_now(&rig, FAKE_TIP, "submit-1");
    assert_eq!(
        (code, out["answer"].as_str()),
        (0, Some("applied")),
        "{out}"
    );
    run_request(&rig, "wr-1", "0", "applied");
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "completed".to_string())],
        "{done:?}"
    );
    assert_eq!(row(&rig)["state"], "SUBMITTED");
    assert_eq!(row(&rig)["tip"], FAKE_TIP);
    assert_eq!(rig.show(&id)["state"], "COMPLETED");
    assert!(!holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(requests(&rig), 1);
}

/// One refused submit under a claim that lapsed again before it applied: the request finishes
/// refused, the lock lapses, and a pass reads the answer.
fn refused_under_a_lapse(rig: &Rig, request: &str) -> Reconciled {
    run_request(rig, request, "3", "refused");
    lapsed(rig);
    rig.pass()
}

#[test_id(to0mklv)]
#[test]
fn a_submit_refused_after_the_claim_lapsed_is_asked_again_and_applies_the_tip_once() {
    let (rig, id, _scheduler) = asking_rig_until(LAPSED_LEASE);
    let r = repos(&rig);
    lapsed(&rig);
    gone(&rig, &r);
    rig.pass();
    assert_eq!(requests(&rig), 1);
    let done = refused_under_a_lapse(&rig, "wr-1");
    assert!(done.steps.is_empty(), "{done:?}");
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "PENDING", "{shown}");
    assert_eq!(shown["holds_slot"], true);
    assert_eq!(shown["asks"].as_array().unwrap().len(), 2, "{shown}");
    assert_eq!(row(&rig)["state"], "WORKING");
    assert!(holds(&rig).contains(&"result-owed".to_string()));
    rig.pass();
    assert_eq!(requests(&rig), 2, "the new ask is sent once");
    let (code, out) = submit_now(&rig, FAKE_TIP, "submit-2");
    assert_eq!(
        (code, out["answer"].as_str()),
        (0, Some("applied")),
        "{out}"
    );
    run_request(&rig, "wr-2", "0", "applied");
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "completed".to_string())],
        "{done:?}"
    );
    assert_eq!(row(&rig)["state"], "SUBMITTED");
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(rig.pass(), Reconciled::default());
}

/// A result whose submit is refused under every claim taken for it, and so cannot settle itself.
fn stranded() -> (Rig, String, Repos, testkit::TempDir) {
    let (rig, id, scheduler) = asking_rig_until(LAPSED_LEASE);
    let r = repos(&rig);
    lapsed(&rig);
    gone(&rig, &r);
    rig.pass();
    let mut request = 1;
    let done = loop {
        let done = refused_under_a_lapse(&rig, &format!("wr-{request}"));
        if !done.steps.is_empty() {
            break done;
        }
        rig.pass();
        request += 1;
        assert!(request < 6, "the refusals never ran out");
    };
    assert_eq!(
        done.steps,
        [(id.clone(), "stranded".to_string())],
        "{done:?}"
    );
    (rig, id, r, scheduler)
}

#[test_id(teej095)]
#[test]
fn a_result_whose_submits_keep_being_refused_is_stranded_with_its_evidence_and_its_slot_freed() {
    let (rig, id, r, _scheduler) = stranded();
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "FAILED", "{shown}");
    assert_eq!(shown["holds_slot"], false);
    let outcome = shown["outcome"].as_str().unwrap();
    assert!(
        outcome.starts_with("stranded: ")
            && outcome.contains(FAKE_TIP)
            && outcome.contains("retry-result")
            && outcome.contains("discard-result"),
        "{outcome}"
    );
    assert!(shown["asks"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["state"] == "Refused"));
    assert_eq!(releases(&rig, &id), 1);
    assert_eq!(row(&rig)["state"], "WORKING");
    assert!(holds(&rig).contains(&"result-owed".to_string()));
    assert_eq!(branch_tip(&r), r.base);
    assert_eq!(rig.pass(), Reconciled::default());
    assert_eq!(releases(&rig, &id), 1);
}

#[test_id(tm03tf8)]
#[test]
fn an_operators_retry_of_a_stranded_result_applies_the_recorded_tip_once() {
    let (rig, id, _r, _scheduler) = stranded();
    let retried = rig.ok(&["retry-result", &id, "--by", "operator"]);
    assert_eq!(retried["tip"], FAKE_TIP, "{retried}");
    let request = retried["request"].as_str().unwrap();
    let queued = rig.ok(&["work-request", "show", request]);
    assert_eq!(queued["argv"][3], "--tip");
    assert_eq!(queued["argv"][4], FAKE_TIP);
    let (code, out) = submit_now(&rig, FAKE_TIP, "retry-1");
    assert_eq!(
        (code, out["answer"].as_str()),
        (0, Some("applied")),
        "{out}"
    );
    let (code, why) = rig.lc(&["retry-result", &id]);
    assert_eq!(
        code, 3,
        "a second retry finds no claim to apply under: {why}"
    );
    assert_eq!(row(&rig)["state"], "SUBMITTED");
    assert_eq!(rig.show(&id)["state"], "FAILED");
    assert_eq!(releases(&rig, &id), 1);
}

#[test_id(tsdy90o)]
#[test]
fn an_operators_discard_of_a_stranded_result_applies_nothing_and_frees_the_item() {
    let (rig, id, r, _scheduler) = stranded();
    let discarded = rig.ok(&["discard-result", &id, "--by", "operator"]);
    assert_eq!(discarded["tip"], FAKE_TIP, "{discarded}");
    assert_eq!(row(&rig)["state"], "READY");
    assert!(holds(&rig).is_empty());
    assert_eq!(branch_tip(&r), r.base);
    let shown = rig.show(&id);
    assert!(
        shown["outcome"].as_str().unwrap().contains(FAKE_TIP),
        "{shown}"
    );
    assert_eq!(shown["holds_slot"], false);
    assert_eq!(releases(&rig, &id), 1);
    let (code, why) = rig.lc(&["retry-result", &id]);
    assert_eq!(code, 3, "{why}");
}

#[test_id(tlayno8)]
#[test]
fn an_owed_attempt_whose_item_left_working_is_stranded_not_settled_with_its_tip_unapplied() {
    let (rig, id, _scheduler) = asking_rig_until(LAPSED_LEASE);
    let r = repos(&rig);
    lapsed(&rig);
    rig.ok(&["unhold", BEAD, "result-owed", "operator"]);
    rig.ok(&["unclaim", BEAD, "dwarf-x@1.2"]);
    gone(&rig, &r);
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "stranded".to_string())],
        "{done:?}"
    );
    let shown = rig.show(&id);
    assert_eq!(shown["state"], "FAILED", "{shown}");
    assert_eq!(shown["holds_slot"], false);
    assert!(
        shown["outcome"].as_str().unwrap().contains(FAKE_TIP),
        "{shown}"
    );
    assert_eq!(releases(&rig, &id), 1);
    let (code, why) = rig.lc(&["retry-result", &id]);
    assert_eq!(
        code, 3,
        "an item that left WORKING has nothing to retry on: {why}"
    );
}

#[test_id(tiwyd02)]
#[test]
fn an_owed_attempt_whose_lapsed_claim_a_successor_took_settles_superseded_and_touches_nothing_of_the_successor(
) {
    let rig = crate::attempts::rig_on_lock_clock(&[]);
    let r = repos(&rig);
    let id = owed_until(&rig, LAPSED_LEASE);
    rig.adapter_says(&format!("ended:{id}"));
    rig.answer("tip-answer", &r.tip);
    rig.answer("sync-answer", "unreachable");
    rig.pass();
    lapsed(&rig);
    rig.ok(&["unhold", BEAD, "result-owed", "operator"]);
    rig.ok(&["unclaim", BEAD, "dwarf-x@1.2"]);
    let next = rig.on_executor(crate::attempts::OTHER_SLOT, "RUNNING");
    claim(&rig, &next, "dwarf-y");
    let before = (
        row(&rig)["state"].clone(),
        row(&rig)["holder"].clone(),
        holds(&rig),
        rig.ok(&["submit-observe", BEAD])["fence"].clone(),
    );
    let done = rig.pass();
    assert_eq!(
        done.steps,
        [(id.clone(), "superseded".to_string())],
        "{done:?}"
    );
    assert_eq!(
        (
            row(&rig)["state"].clone(),
            row(&rig)["holder"].clone(),
            holds(&rig),
            rig.ok(&["submit-observe", BEAD])["fence"].clone(),
        ),
        before
    );
    assert_eq!(rig.show(&next)["holds_slot"], true);
    assert_eq!(releases(&rig, &id), 1);
}

fn broker_turn(rig: &Rig, exec: worker_host::broker_exec::Exec) -> (String, String) {
    use deciders::broker_exec::decide;
    let list = |state: &str| -> Vec<Value> {
        serde_json::from_value(rig.ok(&["work-request", "list", "--state", state])).unwrap()
    };
    let (effects, _) = decide(&list("queued"), &list("running"), 0);
    let [decider::Effect::Request(run)] = effects.as_slice() else {
        panic!("one run: {effects:?}");
    };
    let said = worker_host::broker_exec::run(rig.store.socket(), &run.input, exec).unwrap();
    (run.key.clone(), said)
}

#[test_id(tz5d2km)]
#[test]
fn a_submit_running_when_the_executor_restarts_is_run_again_at_once_and_submitted_once() {
    let (rig, id, _scheduler) = asking_rig();
    rig.ok(&["send-ask", &id]);
    rig.ok(&[
        "work-request",
        "take",
        "wr-1",
        "--runner",
        "broker-exec@4000000000.1",
    ]);

    let (key, _) = broker_turn(&rig, &|_, _| unreachable!("the cut runs no program"));
    assert_eq!(key, "broker.exec:wr-1:lost");
    let (key, _) = broker_turn(&rig, &|request, _| {
        let (code, out) = submit_now(&rig, FAKE_TIP, "submit-1");
        assert_eq!(
            (code, out["answer"].as_str()),
            (0, Some("applied")),
            "{out}"
        );
        rig.ok(&[
            "work-request",
            "finish",
            request,
            "--code",
            "0",
            "--answer",
            "applied",
        ]);
        (0, String::new())
    });
    assert_eq!(key, "broker.exec:wr-1:again");

    let request = rig.ok(&["work-request", "show", "wr-1"]);
    assert_eq!(
        (request["state"].as_str(), request["code"].as_i64()),
        (Some("done"), Some(0)),
        "{request}"
    );
    assert_eq!(row(&rig)["state"], "SUBMITTED");
    assert_eq!(requests(&rig), 1);
}
