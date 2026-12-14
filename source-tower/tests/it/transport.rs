// This is the one test of the program that starts a binary: what it proves is the transport itself
// (the socket handed over as descriptor 0, the line framing, a request run against the host, the
// exit when the socket closes), which no in-process call reaches (`law-a-unit-test-calls-no-binary`).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};

use runtime::programs::{Request, Response};

pub fn ask(
    to: &mut UnixStream,
    from: &mut impl BufRead,
    id: u64,
    fact: &str,
    input: &str,
) -> Response {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let request = Request {
        id,
        fact: fact.into(),
        input: input.into(),
        now_ms,
        deadline_ms: 5_000,
    };
    writeln!(to, "{}", serde_json::to_string(&request).unwrap()).unwrap();
    let mut line = String::new();
    from.read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
}

#[test_id(t2no0y5)]
#[test]
fn the_program_runs_a_request_over_its_socket_names_a_fact_it_does_not_publish_and_exits_when_it_closes(
) {
    let run = testkit::TempDir::new("source-tower");
    let toml = spira_config::process::fixture_toml(
        run.path(),
        &[("SPIRA_RUN", &run.path().display().to_string())],
    );
    // The lapse marker's path comes from the sweep's config, which resolves a release.
    let release = run.path().join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    testkit::write_exe(release.join("bin/spira-lc"), "#!/bin/sh\n");
    let (ours, theirs) = UnixStream::pair().unwrap();
    let mut child = Command::new(testkit::bin_exe("source-tower"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_RELEASE", &release)
        .env("SPIRA_HOME", spira_config::process::fixture_home())
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::null())
        .spawn()
        .expect("source-tower starts");

    let mut to = ours.try_clone().unwrap();
    let mut from = BufReader::new(ours);
    let line = r#"{"text":"watchtower: swept","lapsed_now":"20260101T000000Z"}"#;
    let logged = ask(&mut to, &mut from, 7, "log", line);
    assert_eq!((logged.id, logged.err), (7, None));
    let text = std::fs::read_to_string(run.path().join("watchtower.log")).unwrap();
    assert!(
        text.trim_end().ends_with("spira: watchtower: swept"),
        "{text}"
    );
    let marker = std::fs::read_to_string(run.path().join("lapsed.swept")).unwrap();
    assert_eq!(marker, "20260101T000000Z\n");

    let unknown = ask(&mut to, &mut from, 8, "sweep.nothing", "");
    assert_eq!(unknown.id, 8);
    assert!(unknown.err.unwrap().contains("publishes no fact"));

    drop(to);
    drop(from);
    assert!(
        child.wait().unwrap().success(),
        "it exits when its socket closes"
    );
}
