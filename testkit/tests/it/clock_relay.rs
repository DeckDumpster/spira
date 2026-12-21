//! The relay in front of a served store, against a scripted server: the answers no real
//! hold can produce on demand, and what reaches the client.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use testkit::clock_relay::{self, Clock, Cuts};
use testkit::{Signal, TempDir};

/// Exit code, stdout, stderr, `read_ended`; a negative code drops the call unanswered, at once
/// for [`DROP`] and when released for [`HELD_DROP`]; [`HELD_OK`] answers when released.
type Scripted = (i32, &'static str, &'static str, bool);
const DROP: i32 = -1;
const HELD_DROP: i32 = -2;
const HELD_OK: i32 = -3;

/// The server's answers in order, the last repeating; `seen` holds each request's id and argv.
struct Server {
    _dir: TempDir,
    front: std::path::PathBuf,
    seen: Arc<Mutex<Vec<(String, String)>>>,
    cuts: Cuts,
    release: mpsc::Sender<()>,
}

fn server(answers: &'static [Scripted], cap: Duration) -> Server {
    let dir = TempDir::new("clock-relay");
    let (front, upstream) = (dir.join("lc.sock"), dir.join("served.sock"));
    let listener = UnixListener::bind(&upstream).expect("a socket");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let ids = seen.clone();
    let (release, released) = mpsc::channel::<()>();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            BufReader::new(&stream)
                .read_line(&mut line)
                .expect("a head");
            let head: serde_json::Value = serde_json::from_str(line.trim()).expect("json");
            let mut ids = ids.lock().unwrap();
            let word = |v: &serde_json::Value| v.as_str().expect("a word").to_string();
            let argv: Vec<String> = head["argv"].as_array().unwrap().iter().map(word).collect();
            ids.push((word(&head["request_id"]), argv.join(" ")));
            let (code, out, err, ended) = answers[(ids.len() - 1).min(answers.len() - 1)];
            drop(ids);
            if code == HELD_DROP || code == HELD_OK {
                released.recv().expect("the test releases");
            }
            if code == DROP || code == HELD_DROP {
                continue;
            }
            let code = code.max(0);
            let _ = write!(
                &stream,
                "{{\"exit_code\":{code},\"len\":{},\"err_len\":{},\"read_ended\":{ended}}}\n{out}{err}",
                out.len(),
                err.len()
            );
        }
    });
    let cuts = Cuts::new(Signal::new(Vec::new()));
    clock_relay::front(&front, upstream, cuts.clone(), cap);
    Server {
        _dir: dir,
        front,
        seen,
        cuts,
        release,
    }
}

impl Server {
    /// What a client that sends a `content create` is answered: exit code, stdout, stderr.
    fn create(&self) -> (i64, String, String) {
        self.sends(&["content", "create", "t"])
    }

    fn sends(&self, argv: &[&str]) -> (i64, String, String) {
        let stream = UnixStream::connect(&self.front).expect("the relay");
        let head = serde_json::json!({"argv": argv, "request_id": "call:1"});
        (&stream).write_all(format!("{head}\n").as_bytes()).unwrap();
        let mut from = BufReader::new(&stream);
        let mut line = String::new();
        from.read_line(&mut line).expect("a head");
        let head: serde_json::Value = serde_json::from_str(line.trim()).expect("json");
        let mut text = |key: &str| {
            let mut bytes = vec![0; head[key].as_u64().unwrap_or(0) as usize];
            from.read_exact(&mut bytes).expect("the body");
            String::from_utf8(bytes).unwrap()
        };
        let (out, err) = (text("len"), text("err_len"));
        (head["exit_code"].as_i64().unwrap(), out, err)
    }

    fn seen(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|(id, _)| id.clone()).collect()
    }

    fn argvs(&self) -> Vec<String> {
        let seen = self.seen.lock().unwrap();
        seen.iter().map(|(_, argv)| argv.clone()).collect()
    }

    fn clocks(&self) -> Vec<Clock> {
        self.cuts.read().iter().map(|(_, k)| *k).collect()
    }
}

const BUDGET: &str = "spira-lc content: cannot tell: policy: the step did not start, 2549 ms already spent against the request's guard budget of 2250 ms (SPIRA_LC_REQUEST_DEADLINE_MS)\n";

#[test_id(tgx7law)]
#[test]
fn a_spent_guard_budget_is_sent_again_under_the_same_id_and_the_real_answer_reaches_the_client() {
    let s = server(
        &[(2, "", BUDGET, false), (0, "sp-a\n", "", false)],
        clock_relay::CAP,
    );
    assert_eq!(s.create(), (0, "sp-a\n".into(), String::new()));
    assert_eq!(s.seen(), ["call:1", "call:1"]);
    assert_eq!(s.clocks(), [Clock::BudgetSpent]);
}

#[test_id(ttkoyrw)]
#[test]
fn a_commit_refused_past_the_deadline_is_sent_again_under_a_new_id() {
    let s = server(
        &[
            (2, r#"{"cannot_tell":"deadline"}"#, "", false),
            (0, "done", "", false),
        ],
        clock_relay::CAP,
    );
    assert_eq!(s.create().1, "done");
    let seen = s.seen();
    assert_ne!(
        seen[0], seen[1],
        "the refusal is the recorded answer of its id"
    );
}

#[test_id(t03vdqj)]
#[test]
fn a_refusal_the_code_gave_reaches_the_client_after_one_send() {
    let s = server(
        &[(
            2,
            "",
            "spira-lc content: cannot tell: the filing policy cannot be read\n",
            false,
        )],
        clock_relay::CAP,
    );
    let (code, _, err) = s.create();
    assert_eq!(code, 2);
    assert_eq!(
        err,
        "spira-lc content: cannot tell: the filing policy cannot be read\n"
    );
    assert_eq!(s.seen().len(), 1);
    assert!(s.clocks().is_empty());
}

#[test_id(tsasdvd)]
#[test]
fn a_request_only_ever_answered_by_the_clock_fails_at_the_cap_naming_what_it_waited_for() {
    let s = server(&[(2, "", BUDGET, false)], Duration::from_millis(200));
    let (code, _, err) = s.create();
    assert_eq!(code, 2);
    assert!(err.starts_with("served store: waited "), "{err}");
    assert!(err.contains("`content create`"), "{err}");
    assert!(err.contains("guard budget"), "{err}");
}

#[test_id(t1e1ssf)]
#[test]
fn a_call_dropped_after_the_clock_answered_is_not_passed_on_as_a_drop_to_the_client() {
    let s = server(
        &[(2, "", BUDGET, false), (DROP, "", "", false)],
        Duration::from_millis(200),
    );
    let (code, _, err) = s.create();
    assert_eq!(code, 2);
    assert!(err.starts_with("served store: waited "), "{err}");
    assert!(err.contains("guard budget"), "{err}");
}

const CUT: Scripted = (2, "cannot tell: deadline", "", false);

#[test_id(twjutpd)]
#[test]
fn a_read_ended_at_its_limit_is_read_again() {
    let s = server(
        &[
            (2, "", "cannot tell: the read ended", true),
            (0, "[]", "", false),
        ],
        clock_relay::CAP,
    );
    assert_eq!(s.sends(&["content", "dep", "list", "sp-a"]).1, "[]");
    assert_eq!(s.clocks(), [Clock::ReadEnded]);
}

#[test_id(tdl1cut)]
#[test]
fn the_stores_own_deadline_wording_is_read_again() {
    let s = server(
        &[
            (2, "cannot tell: Deadline", "", false),
            (0, "[]", "", false),
        ],
        clock_relay::CAP,
    );
    assert_eq!(s.sends(&["create-bead", "sp-a"]).1, "[]");
    assert_eq!(s.clocks(), [Clock::DeadlineCut]);
}

#[test_id(ttb6frq)]
#[test]
fn an_answer_that_keeps_saying_a_read_ended_fails_at_the_cap_naming_it() {
    let s = server(
        &[(2, "", "cannot tell: the write is unknown", true)],
        Duration::from_millis(200),
    );
    let (code, _, err) = s.create();
    assert_eq!(code, 2);
    assert!(err.starts_with("served store: waited "), "{err}");
    assert!(err.contains("the write is unknown"), "{err}");
    assert!(s.seen().iter().all(|id| id == "call:1"), "{:?}", s.seen());
}

const UNHELD: Scripted = (
    0,
    r#"{"bead":{"claim":{"blocks":[],"labels":["a"],"parent":null}}}"#,
    "",
    false,
);
const HELD: Scripted = (
    0,
    r#"{"bead":{"claim":{"blocks":["sp-b"],"labels":["a","b"],"parent":"sp-p"}}}"#,
    "",
    false,
);
const SEEN: Scripted = (0, r#"{"events":[],"through":7}"#, "", false);

#[test_id(tm4hanu)]
#[test]
fn a_cut_write_is_answered_once_the_store_holds_what_it_owes() {
    let writes: [(&[&str], Scripted, Scripted); 5] = [
        (&["content", "dep", "add", "sp-a", "sp-b"], UNHELD, HELD),
        (&["content", "dep", "remove", "sp-a", "sp-b"], HELD, UNHELD),
        (&["content", "label", "add", "sp-a", "b"], UNHELD, HELD),
        (
            &["content", "update", "sp-a", "--remove-label=b"],
            HELD,
            UNHELD,
        ),
        (
            &["content", "update", "sp-a", "--parent", "sp-p"],
            UNHELD,
            HELD,
        ),
    ];
    for (argv, before, after) in writes {
        let answers = Box::leak(Box::new([CUT, (0, "ok", "", false), before, SEEN, after]));
        let s = server(answers, clock_relay::CAP);
        assert_eq!(s.sends(argv).1, "ok");
        let argvs = s.argvs();
        assert_eq!(argvs.len(), 5, "{argv:?}: {argvs:?}");
        assert!(
            argvs[3].starts_with("watch lifecycle/sp-a --from-rev 0 "),
            "{argvs:?}"
        );
        let mut ids = s.seen().split_off(2);
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 3, "a recorded watch is replayed to its id");
    }
}

#[test_id(twyu3uc)]
#[test]
fn a_call_the_server_drops_is_dropped_for_the_client_to_send_again() {
    let s = server(&[(DROP, "", "", false)], clock_relay::CAP);
    let stream = UnixStream::connect(&s.front).expect("the relay");
    (&stream)
        .write_all(b"{\"argv\":[\"list\"],\"request_id\":\"call:1\"}\n")
        .unwrap();
    let mut got = Vec::new();
    (&stream).read_to_end(&mut got).expect("the close");
    assert_eq!(String::from_utf8_lossy(&got), "");
}

/// A client that bounds each read as the store's does, having been kept waiting once.
fn kept_waiting(s: &Server) -> UnixStream {
    let stream = UnixStream::connect(&s.front).expect("the relay");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    (&stream)
        .write_all(b"{\"argv\":[\"list\"],\"request_id\":\"call:1\"}\n")
        .unwrap();
    let mut space = [0];
    (&stream)
        .read_exact(&mut space)
        .expect("something to read inside the client's bound");
    assert_eq!(&space, b" ");
    stream
}

fn rest(stream: UnixStream) -> String {
    let mut got = String::new();
    BufReader::new(stream)
        .read_to_string(&mut got)
        .expect("the answer");
    got.trim_start().to_string()
}

#[test_id(tds59si)]
#[test]
fn a_client_is_kept_waiting_while_the_server_has_not_answered() {
    let s = server(&[(HELD_OK, "ok", "", false)], clock_relay::CAP);
    let stream = kept_waiting(&s);
    s.release.send(()).unwrap();
    assert!(rest(stream).ends_with("\nok"));
}

#[test_id(tmd2rwm)]
#[test]
fn a_drop_the_client_has_been_kept_waiting_through_is_sent_again_under_the_same_id() {
    let s = server(
        &[(HELD_DROP, "", "", false), (0, "ok", "", false)],
        clock_relay::CAP,
    );
    let stream = kept_waiting(&s);
    s.release.send(()).unwrap();
    assert!(rest(stream).ends_with("\nok"));
    assert_eq!(s.seen(), ["call:1", "call:1"]);
}

#[test_id(t0kzrp5)]
#[test]
fn a_cut_create_of_a_type_that_has_no_row_waits_for_none() {
    let s = server(&[CUT, (0, "sp-a\n", "", false)], clock_relay::CAP);
    let (_, out, _) = s.sends(&["content", "create", "t", "--type", "decision"]);
    assert_eq!(out, "sp-a\n");
    assert_eq!(s.seen().len(), 2);
}

/// A program named `name` that fails with the guard's refusal once, then prints `sp-a`.
fn refused_once(dir: &TempDir, name: &str, first_exit: i32) -> std::path::PathBuf {
    let program = dir.join(name);
    testkit::write_exe(
        &program,
        &format!(
            "#!/bin/sh\nif [ -e '{0}' ]; then echo sp-a; else : > '{0}'; printf %s \"{1}\" >&2; exit {first_exit}; fi\n",
            dir.join("ran").display(),
            BUDGET.trim_end(),
        ),
    );
    program
}

fn rerun(program: &std::path::Path, arg: &str) -> std::process::Output {
    let make = || {
        let mut c = std::process::Command::new(program);
        c.arg(arg);
        c
    };
    clock_relay::rerun(make, clock_relay::CAP)
}

#[test_id(t42xf96)]
#[test]
fn a_content_write_refused_by_its_own_guards_clock_is_run_again() {
    let dir = TempDir::new("clock-rerun");
    let out = rerun(&refused_once(&dir, "spira-lc", 2), "content");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "sp-a\n");
}

#[test_id(tqkrjco)]
#[test]
fn a_program_that_may_have_written_already_is_not_run_again() {
    for (name, arg, exit) in [
        ("steward", "overrule", 2),
        ("spira-lc", "work", 2),
        ("spira-lc", "content", 0),
    ] {
        let dir = TempDir::new("clock-rerun-once");
        let out = rerun(&refused_once(&dir, name, exit), arg);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{name} {arg}");
    }
}
