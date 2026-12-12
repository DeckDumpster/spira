//! `dwarves pool|set|unset` tell the running scheduler which key changed and print its answer.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

const TARGET: &str = "[spira]\nid_prefix = \"sp\"\nmax_live_dwarves = 5\n";

struct Scheduler {
    asked: Arc<Mutex<Vec<Vec<String>>>>,
}

/// `Some((exit_code, body))` answers a request; `None` leaves the connection open and silent.
type Answer = fn(&[String]) -> Option<(i32, String)>;

fn serve(listener: UnixListener, answer: Answer) -> Scheduler {
    let asked: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let seen = Arc::clone(&asked);
    std::thread::spawn(move || {
        let mut silent = vec![];
        for mut conn in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&conn).read_line(&mut line).is_err() {
                continue;
            }
            let argv: Vec<String> = serde_json::from_str(line.trim()).unwrap_or_default();
            seen.lock().unwrap().push(argv.clone());
            match answer(&argv) {
                Some((code, body)) => {
                    let head = serde_json::json!({"exit_code": code, "len": body.len()});
                    let _ = write!(conn, "{head}\n{body}");
                }
                None => silent.push(conn),
            }
        }
    });
    Scheduler { asked }
}

struct Ran {
    code: i32,
    stdout: String,
    asked: Vec<Vec<String>>,
}

fn run(args: &[&str], answer: Answer) -> Ran {
    run_with(args, answer, true, true)
}

fn run_with(args: &[&str], answer: Answer, writable: bool, socket_named: bool) -> Ran {
    let d = testkit::TempDir::new("dwarves-told");
    let target = if writable {
        d.path().join("target.toml")
    } else {
        d.path().join("absent").join("target.toml")
    };
    if writable {
        std::fs::write(&target, TARGET).unwrap();
    }
    let sock = d.path().join("scheduler.sock");
    let sched = serve(UnixListener::bind(&sock).unwrap(), answer);
    let named = sock.display().to_string();
    let declared: &[(&str, &str)] = if socket_named {
        &[("SPIRA_RUNTIME_SOCKET", &named)]
    } else {
        &[]
    };
    let toml = spira_config::process::fixture_toml(d.path(), declared);
    let out = Command::new(testkit::bin_exe("dwarves"))
        .env_clear()
        .env("SPIRA_TOML", toml)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .env("SPIRA_TOML_FILE", &target)
        .args(args)
        .output()
        .unwrap();
    let asked = sched.asked.lock().unwrap().clone();
    Ran {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        asked,
    }
}

fn ok(body: serde_json::Value) -> Option<(i32, String)> {
    Some((0, body.to_string()))
}

fn takes_three(argv: &[String]) -> Option<(i32, String)> {
    match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["scheduler", "repin", _] => {
            ok(serde_json::json!({"state": "pending", "held": "5", "wanted": "3"}))
        }
        ["scheduler", "running", _] => Some((0, "3".into())),
        _ => Some((1, "unknown".into())),
    }
}

fn waits_for_a_turn(argv: &[String]) -> Option<(i32, String)> {
    match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["scheduler", "repin", _] => {
            ok(serde_json::json!({"state": "pending", "held": "5", "wanted": "3"}))
        }
        ["scheduler", "running", _] => Some((0, "5".into())),
        ["scheduler", "tasks"] => {
            ok(serde_json::json!({"repin": {"waits": "the sentinel to finish the pass it is on"}}))
        }
        _ => Some((1, "unknown".into())),
    }
}

fn refuses(argv: &[String]) -> Option<(i32, String)> {
    match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["scheduler", "tasks"] => ok(
            serde_json::json!({"repin": {"waits": "re-pin refused: sentinel-call: no such limit"}}),
        ),
        _ => waits_for_a_turn(argv),
    }
}

fn already_held(argv: &[String]) -> Option<(i32, String)> {
    match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["scheduler", "repin", _] => {
            ok(serde_json::json!({"state": "unchanged", "held": "3", "wanted": "3"}))
        }
        _ => Some((1, "unknown".into())),
    }
}

fn never(_: &[String]) -> Option<(i32, String)> {
    None
}

fn repinned(ran: &Ran, key: &str) -> bool {
    ran.asked.iter().any(|a| a == &["scheduler", "repin", key])
}

#[test_id(t5e1nq0)]
#[test]
fn pool_asks_the_scheduler_to_repin_its_key_and_prints_that_it_did() {
    let ran = run(&["pool", "3"], takes_three);
    assert!(repinned(&ran, "SPIRA_MAX_DWARVES"), "{:?}", ran.asked);
    assert!(
        ran.stdout.contains("scheduler re-pinned SPIRA_MAX_DWARVES"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.code, 0);
}

#[test_id(t8k2wm4)]
#[test]
fn set_and_unset_ask_the_scheduler_to_repin_the_fleet_ceiling_and_never_claim_the_next_pass() {
    for args in [&["set", "2"][..], &["unset"][..]] {
        let ran = run(args, takes_three);
        assert!(
            repinned(&ran, "SPIRA_MAX_LIVE_DWARVES"),
            "{args:?} {:?}",
            ran.asked
        );
        assert!(
            ran.stdout
                .contains("scheduler re-pinned SPIRA_MAX_LIVE_DWARVES"),
            "{args:?} {}",
            ran.stdout
        );
        assert!(!ran.stdout.contains("next sentinel pass"), "{}", ran.stdout);
        assert_eq!(ran.code, 0, "{args:?} {}", ran.stdout);
    }
}

#[test_id(t3c9ar7)]
#[test]
fn a_value_the_scheduler_already_holds_is_printed_as_in_force() {
    let ran = run(&["pool", "3"], already_held);
    assert!(
        ran.stdout
            .contains("in force: the scheduler holds 3 for SPIRA_MAX_DWARVES"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.code, 0);
}

#[test_id(t6d4ph2)]
#[test]
fn a_repin_that_waits_is_printed_as_pending_with_what_it_waits_for_and_not_as_in_force() {
    let ran = run(&["pool", "3"], waits_for_a_turn);
    assert!(
        ran.stdout.contains("pending")
            && ran.stdout.contains("still holds 5 for SPIRA_MAX_DWARVES")
            && ran
                .stdout
                .contains("the sentinel to finish the pass it is on"),
        "{}",
        ran.stdout
    );
    assert!(
        !ran.stdout.contains("re-pinned") && !ran.stdout.contains("in force"),
        "{}",
        ran.stdout
    );
    assert_eq!(ran.code, 0);
}

#[test_id(t9y7bx1)]
#[test]
fn a_repin_the_scheduler_refuses_exits_non_zero_and_says_refused() {
    let ran = run(&["pool", "3"], refuses);
    assert!(
        ran.stdout.contains("refused") && ran.stdout.contains("still holds 5"),
        "{}",
        ran.stdout
    );
    assert_ne!(ran.code, 0);
}

// Bears the library's 5 s read deadline once; the binary takes no shorter one.
#[test_id(t2m8zv6)]
#[test]
fn a_scheduler_that_accepts_and_never_answers_fails_the_verb_and_names_the_old_value_still_held() {
    let ran = run(&["pool", "3"], never);
    assert_ne!(ran.code, 0, "{}", ran.stdout);
    assert!(
        ran.stdout.contains("SPIRA_MAX_DWARVES") && ran.stdout.contains("still holds its old"),
        "{}",
        ran.stdout
    );
}

fn restarts(argv: &[String]) -> Option<(i32, String)> {
    match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["scheduler", "repin", _] => {
            ok(serde_json::json!({"state": "restart", "held": "5", "wanted": "2"}))
        }
        _ => Some((1, "unknown".into())),
    }
}

#[test_id(tw5h1cz)]
#[test]
fn a_key_the_scheduler_reads_only_at_start_is_printed_as_waiting_for_a_restart() {
    for args in [&["set", "2"][..], &["unset"][..]] {
        let ran = run(args, restarts);
        assert!(
            ran.stdout.contains("restart it to take 2"),
            "{args:?} {}",
            ran.stdout
        );
        assert_eq!(ran.code, 0);
    }
}

#[test_id(tj0d6fe)]
#[test]
fn no_scheduler_listening_is_written_and_exits_zero_asking_nothing() {
    let ran = run_with(&["pool", "3"], takes_three, true, false);
    assert!(
        ran.stdout.contains("the scheduler is not running on"),
        "{}",
        ran.stdout
    );
    assert!(ran.asked.is_empty(), "{:?}", ran.asked);
    assert_eq!(ran.code, 0);
}

#[test_id(tb8s3ym)]
#[test]
fn a_write_that_fails_fails_the_verb_and_tells_the_scheduler_nothing() {
    let ran = run_with(&["pool", "3"], takes_three, false, true);
    assert_ne!(ran.code, 0);
    assert!(ran.asked.is_empty(), "{:?}", ran.asked);
}
