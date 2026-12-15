//! A writer against a real broker behind a path that is slow to carry its answers back.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ports::{SeededRng, WallClock};
use spira_pub::{report, Options, Publisher};
use spira_test_id::test_id;
use testkit::broker::Broker;
use testkit::TempDir;

/// A path at `socket` to `broker` that carries the CONNACK at once and everything the broker
/// says after it only after `delay`.
fn late_acks(broker: &Path, socket: &Path, delay: Duration) {
    let listener = UnixListener::bind(socket).unwrap();
    let broker = broker.to_path_buf();
    std::thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        let mut server = UnixStream::connect(&broker).unwrap();
        let (mut up_from, mut up_to) = (client.try_clone().unwrap(), server.try_clone().unwrap());
        std::thread::spawn(move || std::io::copy(&mut up_from, &mut up_to));
        let mut buf = [0u8; 4096];
        let mut first = true;
        while let Ok(n @ 1..) = server.read(&mut buf) {
            if !first {
                std::thread::sleep(delay); // clock-safe: the lateness under test, set against a real flush deadline
            }
            first = false;
            if client.write_all(&buf[..n]).is_err() {
                break;
            }
        }
    });
}

#[test_id(tsw4mnd)]
#[test]
fn a_writer_allowed_longer_to_reach_the_broker_waits_as_long_for_it_to_take_a_value() {
    let d = TempDir::new("late-acks");
    let broker = Broker::up();
    let slow = d.path().join("slow");
    late_acks(broker.socket(), &slow, Duration::from_millis(2500));
    let mut options = Options::new(&slow, Arc::new(WallClock), Box::new(SeededRng::new(1)));
    options.connect_deadline = Duration::from_secs(60); // clock-safe: only ends a hang
    let publisher = Publisher::with("patient", options).unwrap();
    report::retain_on(&publisher, "stop/x", Some(&serde_json::json!(1))).unwrap();
}
