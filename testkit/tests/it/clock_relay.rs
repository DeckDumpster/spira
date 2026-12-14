//! The relay in front of a served filing store, against a scripted server: the answers no real
//! hold can produce on demand, and what reaches the client.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use testkit::clock_relay::{self, Clock, Cuts};
use testkit::{Signal, TempDir};

type Scripted = (i32, &'static str, &'static str);

/// The server's answers in order, the last repeating; `seen` holds each request's id.
struct Server {
    _dir: TempDir,
    front: std::path::PathBuf,
    seen: Arc<Mutex<Vec<String>>>,
    cuts: Cuts,
}

fn server(answers: &'static [Scripted], cap: Duration) -> Server {
    let dir = TempDir::new("clock-relay");
    let (front, upstream) = (dir.join("lc.sock"), dir.join("served.sock"));
    let listener = UnixListener::bind(&upstream).expect("a socket");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let ids = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            BufReader::new(&stream)
                .read_line(&mut line)
                .expect("a head");
            let head: serde_json::Value = serde_json::from_str(line.trim()).expect("json");
            let mut ids = ids.lock().unwrap();
            ids.push(head["request_id"].as_str().expect("an id").to_string());
            let (code, out, err) = answers[(ids.len() - 1).min(answers.len() - 1)];
            let _ = write!(
                &stream,
                "{{\"exit_code\":{code},\"len\":{},\"err_len\":{}}}\n{out}{err}",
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
    }
}

impl Server {
    /// What a client that sends a `content create` is answered: exit code, stdout, stderr.
    fn create(&self) -> (i64, String, String) {
        let stream = UnixStream::connect(&self.front).expect("the relay");
        (&stream)
            .write_all(b"{\"argv\":[\"content\",\"create\",\"t\"],\"request_id\":\"call:1\"}\n")
            .unwrap();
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
        self.seen.lock().unwrap().clone()
    }

    fn clocks(&self) -> Vec<Clock> {
        self.cuts.read().iter().map(|(_, k)| *k).collect()
    }
}

const BUDGET: &str = "spira-lc content: cannot tell: policy: the step did not start, 2549 ms already spent against the request's guard budget of 2250 ms (SPIRA_LC_REQUEST_DEADLINE_MS)\n";

#[test_id(tgx7law)]
#[test]
fn a_spent_guard_budget_is_sent_again_under_the_same_id_and_the_real_answer_reaches_the_client() {
    let s = server(&[(2, "", BUDGET), (0, "sp-a\n", "")], clock_relay::CAP);
    assert_eq!(s.create(), (0, "sp-a\n".into(), String::new()));
    assert_eq!(s.seen(), ["call:1", "call:1"]);
    assert_eq!(s.clocks(), [Clock::BudgetSpent]);
}

#[test_id(ttkoyrw)]
#[test]
fn a_commit_refused_past_the_deadline_is_sent_again_under_a_new_id() {
    let s = server(
        &[(2, r#"{"cannot_tell":"deadline"}"#, ""), (0, "done", "")],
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
    let s = server(&[(2, "", BUDGET)], Duration::from_millis(200));
    let (code, _, err) = s.create();
    assert_eq!(code, 2);
    assert!(err.starts_with("served filing store: waited "), "{err}");
    assert!(err.contains("`content create`"), "{err}");
    assert!(err.contains("guard budget"), "{err}");
}
