#[macro_use]
extern crate spira_test_id;

mod clock_relay;
mod freshness;
mod package;
#[cfg(target_os = "linux")]
mod scaling;

use testkit::{broker, TempDir};

#[test_id(t7862n3)]
#[test]
#[should_panic(expected = "mosquitto exited before it reported ready")]
fn a_broker_that_exits_before_it_is_ready_fails_the_start_naming_its_status() {
    let dir = TempDir::new("mq-bad");
    let conf = dir.join("mosquitto.conf");
    std::fs::write(&conf, "no_such_setting 1\n").unwrap();
    broker::Process::start(&dir, &conf);
}

#[test_id(th3sq6d)]
#[test]
fn a_broker_slower_to_answer_than_the_client_default_is_still_waited_for() {
    let (broker, dir) = (broker::Broker::up(), TempDir::new("mq-slow"));
    let slow = dir.join("s");
    broker::slow_path(broker.socket(), &slow, std::time::Duration::from_secs(6));
    broker::answered(&slow);
}

/// Which part a re-run of this program plays in the test below, which may not edit its own `PATH`.
const PART: &str = "TESTKIT_UP_PART";

fn rerun(filter: &str) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command.arg(filter);
    command
}

#[test_id(tk8us5f)]
#[test]
fn up_returns_only_once_the_broker_has_answered() {
    if std::env::var_os(PART).is_some() {
        return;
    }
    let dir = TempDir::new("mq-stand-in");
    testkit::write_exe(
        dir.join("mosquitto"),
        &format!(
            "#!/bin/sh\n{PART}=broker exec '{}' stand_in_broker\n",
            std::env::current_exe().unwrap().display()
        ),
    );
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );

    let status = rerun("up_against_the_stand_in")
        .env(PART, "up")
        .env("PATH", path)
        .status()
        .unwrap();

    assert!(status.success(), "{status}");
}

#[test_id(tpgt76z)]
#[test]
fn up_against_the_stand_in() {
    if std::env::var(PART).as_deref() != Ok("up") {
        return;
    }
    let broker = broker::Broker::up();
    assert!(
        broker.socket().with_file_name("answered").exists(),
        "up returned before the broker answered a CONNECT"
    );
}

/// A `mosquitto` that reports ready and only then serves.
#[test_id(tp2ojic)]
#[test]
fn stand_in_broker() {
    use std::io::{Read, Write};
    use std::os::unix::net::{UnixDatagram, UnixListener};
    if std::env::var(PART).as_deref() != Ok("broker") {
        return;
    }
    let listener = UnixListener::bind("s").unwrap();
    UnixDatagram::unbound()
        .unwrap()
        .send_to(b"READY=1", std::env::var_os("NOTIFY_SOCKET").unwrap())
        .unwrap();
    // One that says nothing only asked whether anything listens.
    let mut client = listener
        .incoming()
        .map(Result::unwrap)
        .find_map(|mut c| c.read_exact(&mut [0; 2]).is_ok().then_some(c))
        .unwrap();
    std::fs::write("answered", "").unwrap();
    client.write_all(&[0x20, 2, 0, 0]).unwrap(); // CONNACK, accepted
    std::io::copy(&mut client, &mut std::io::sink()).unwrap();
}
