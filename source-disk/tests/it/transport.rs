// This is the one test of the hosted-program work that starts a binary: what it proves is the
// transport itself (the socket handed over as descriptor 0, the line framing, the exit when the
// socket closes), which no in-process call reaches (`law-a-unit-test-calls-no-binary`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

use runtime::programs::{Request, Response};

#[test_id(tjwagq7)]
#[test]
fn the_program_answers_a_message_over_its_socket_with_the_dirty_path_of_a_checkout_and_exits_when_it_closes(
) {
    let repo = testkit::TempDir::new("source-disk");
    testkit::git(repo.path(), &["init", "-q"]);
    std::fs::write(repo.path().join("note.md"), "uncommitted").unwrap();

    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(testkit::bin_exe("source-disk"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .spawn()
        .expect("source-disk starts");

    let mut to = ours.try_clone().unwrap();
    let mut from = BufReader::new(ours);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let request = Request {
        id: 7,
        fact: "wiki.dirty".into(),
        input: serde_json::json!({ "wiki": repo.path() }).to_string(),
        now_ms,
        deadline_ms: 5_000,
        because: None,
    };
    writeln!(to, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    let response: Response = serde_json::from_str(&line).unwrap();
    assert_eq!((response.id, response.err), (7, None), "{line}");
    let wiki: decider::Wiki = serde_json::from_str(&response.ok.unwrap()).unwrap();
    assert_eq!(
        wiki.dirty
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>(),
        ["note.md"]
    );
    assert!(!wiki.not_repo);

    drop(to);
    drop(from);
    assert!(
        child.wait().unwrap().success(),
        "it exits when its socket closes"
    );
}
