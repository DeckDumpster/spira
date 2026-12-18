// This is the one test of the program that starts a binary: what it proves is the transport itself
// (the socket handed over as descriptor 0, the line framing, the exit when the socket closes),
// which no in-process call reaches (`law-a-unit-test-calls-no-binary`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

use runtime::programs::{Request, Response};

#[test_id(t9fjl5s)]
#[test]
fn the_program_answers_messages_over_its_socket_and_exits_when_it_closes() {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(testkit::bin_exe("source-watchers"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .spawn()
        .expect("source-watchers starts");

    let mut to = ours.try_clone().unwrap();
    let mut from = BufReader::new(ours);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let mut ask = |id: u64, fact: &str| {
        let request = Request {
            id,
            fact: fact.into(),
            input: String::new(),
            now_ms,
            deadline_ms: 5_000,
            because: None,
        };
        writeln!(to, "{}", serde_json::to_string(&request).unwrap()).unwrap();
        let mut line = String::new();
        from.read_line(&mut line).unwrap();
        serde_json::from_str::<Response>(&line).unwrap()
    };
    let mail = ask(7, "mail");
    assert_eq!((mail.id, mail.err), (7, None));
    let facts: watcher_pure::facts::MailFacts = serde_json::from_str(&mail.ok.unwrap()).unwrap();
    assert_eq!(
        facts.inputs, None,
        "an environment that names no mail root has no inputs"
    );
    let unknown = ask(8, "disk.free");
    assert_eq!(unknown.id, 8);
    assert!(unknown.err.unwrap().contains("publishes no fact"));

    drop(ask);
    drop((to, from));
    assert!(
        child.wait().unwrap().success(),
        "it exits when its socket closes"
    );
}
