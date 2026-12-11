use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use runtime::programs::{Journaled, Request, Response};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use super::*;

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn fixture(name: &str) -> std::path::PathBuf {
    testkit::manifest_dir()
        .join("../spira-submission/tests/fixtures")
        .join(name)
}

fn config(port: u16) -> spira_submission::Config {
    spira_submission::Config {
        addr: "127.0.0.1".parse().unwrap(),
        port,
        cert: fixture("test-cert.pem"),
        key: fixture("test-key.pem"),
        password_file: "unused".into(),
        user: "operator".into(),
        from: "me@example.org".into(),
        rcpt_domain: "spira".into(),
    }
}

const FAST: Timing = Timing {
    dormant_recheck: Duration::from_millis(20),
    bind_first: Duration::from_millis(10),
    bind_cap: Duration::from_millis(40),
    io: Duration::from_secs(5),
};

/// The scheduler's end of a served program: asks one message at a time and reads its answer.
struct Scheduler {
    to: tokio::net::unix::OwnedWriteHalf,
    from: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    ids: u64,
}

impl Scheduler {
    async fn ask(&mut self, fact: &str, input: &str) -> Result<String, String> {
        self.ids += 1;
        let request = Request {
            id: self.ids,
            fact: fact.into(),
            input: input.into(),
            now_ms: 0,
            deadline_ms: 5_000,
        };
        let line = serde_json::to_string(&request).unwrap();
        self.to
            .write_all(format!("{line}\n").as_bytes())
            .await
            .unwrap();
        let said = self.from.next_line().await.unwrap().expect("an answer");
        let response: Response = serde_json::from_str(&said).unwrap();
        assert_eq!(response.id, request.id);
        response.ok.ok_or_else(|| response.err.unwrap_or_default())
    }
}

fn serving(
    read: impl Fn() -> Round + Send + Sync + 'static,
) -> (Scheduler, tokio::task::JoinHandle<std::io::Result<()>>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let program = tokio::spawn(serve(theirs, Arc::new(read), FAST));
    let (from, to) = ours.into_split();
    (
        Scheduler {
            to,
            from: BufReader::new(from).lines(),
            ids: 0,
        },
        program,
    )
}

/// `probe` asked again until it answers; the thing waited on is the program's own task, so only
/// its answer ends the wait.
async fn eventually(what: &str, mut probe: impl FnMut() -> bool) {
    for _ in 0..6000 {
        if probe() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await; // clock-safe: a 30 s cap on the program's task doing what the test waits for
    }
    panic!("{what}");
}

fn held(port: u16) -> bool {
    std::net::TcpListener::bind(("127.0.0.1", port)).is_err()
}

#[test_id(taz5vj8)]
#[tokio::test]
async fn a_program_takes_no_address_until_it_is_told_to_listen_and_a_probe_is_only_refused() {
    let port = free_port();
    let (mut scheduler, _) = serving(move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    });
    let why = scheduler.ask("release.verify.probe", "").await.unwrap_err();
    assert!(why.contains("publishes no fact"), "{why}");
    assert!(!held(port));
    let said = scheduler.ask(LISTEN, "").await.unwrap();
    assert!(said.contains(&format!("127.0.0.1:{port}")), "{said}");
    assert!(held(port));
}

#[test_id(tp8gj00)]
#[tokio::test]
async fn an_unconfigured_program_is_dormant_and_listens_once_a_config_is_written_with_no_reload() {
    let port = free_port();
    let written = Arc::new(AtomicBool::new(false));
    let seen = written.clone();
    let (mut scheduler, _) = serving(move || Round {
        config: Ok(seen.load(Ordering::SeqCst).then(|| config(port))),
        delivery: None,
    });
    let said = scheduler.ask(LISTEN, "").await.unwrap();
    assert!(said.contains("dormant"), "{said}");
    assert!(!held(port));
    written.store(true, Ordering::SeqCst);
    eventually("the listener took the address", || held(port)).await;
}

#[test_id(t4lzf0i)]
#[tokio::test]
async fn a_bind_that_fails_is_answered_with_its_error_and_tried_again_until_the_address_is_free() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = blocker.local_addr().unwrap().port();
    let (mut scheduler, _) = serving(move || Round {
        config: Ok(Some(config(port))),
        delivery: None,
    });
    let why = scheduler.ask(LISTEN, "").await.unwrap_err();
    assert!(
        why.contains("bind") && why.contains(&port.to_string()),
        "{why}"
    );
    drop(blocker);
    eventually("the listener took the freed address", || {
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    })
    .await;
}

#[test_id(toi5n2z)]
#[tokio::test]
async fn a_reload_of_a_source_this_program_does_not_hold_is_refused_naming_it() {
    let (mut scheduler, _) = serving(|| Round {
        config: Ok(None),
        delivery: None,
    });
    let why = scheduler.ask(RELOAD, "mail.arrived").await.unwrap_err();
    assert!(why.contains("mail.arrived"), "{why}");
}

#[test_id(tey3k11)]
#[tokio::test]
async fn the_program_ends_when_the_schedulers_end_of_the_socket_closes() {
    let (scheduler, program) = serving(|| Round {
        config: Ok(None),
        delivery: None,
    });
    drop(scheduler);
    assert!(program.await.unwrap().is_ok());
}

#[test_id(tav1fpb)]
#[tokio::test]
async fn the_word_that_an_event_was_journaled_is_heard_while_a_message_waits_unanswered() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (from, to) = theirs.into_split();
    let link = Arc::new(Link::new(to, FAST.io));
    let (requests, mut unanswered) = mpsc::unbounded_channel();
    tokio::spawn(read_lines(from, link.clone(), requests));
    let (read, mut write) = ours.into_split();
    let held = Request {
        id: 1,
        fact: LISTEN.into(),
        input: String::new(),
        now_ms: 0,
        deadline_ms: 5_000,
    };
    let line = serde_json::to_string(&held).unwrap();
    write
        .write_all(format!("{line}\n").as_bytes())
        .await
        .unwrap();
    let publishing = tokio::spawn({
        let link = link.clone();
        async move {
            link.publish(
                "submission/<m>",
                "submission",
                runtime::event::EventKind::new("submission.accepted", "{}"),
                true,
                Duration::from_secs(5),
            )
            .await
        }
    });
    let mut lines = BufReader::new(read).lines();
    let said = lines.next_line().await.unwrap().expect("the event line");
    let published: serde_json::Value = serde_json::from_str(&said).unwrap();
    let event = published["published"]["event"].as_u64().unwrap();
    let journaled = serde_json::to_string(&Journaled { event, err: None }).unwrap();
    write
        .write_all(format!("{journaled}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(publishing.await.unwrap(), Ok(()));
    assert_eq!(unanswered.recv().await.map(|r| r.id), Some(1));
}
