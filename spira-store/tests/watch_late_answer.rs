use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::time::Duration;

use spira_store::lc_call::{call_wait, connect_within, exchange_once};
use spira_test_id::test_id;

#[test_id(tyfgkir)]
#[test]
fn a_watch_answered_a_second_and_a_half_after_its_hold_ends_is_received() {
    let dir = testkit::TempDir::new("lc-watch-late");
    let path = dir.join("sock");
    let listener = UnixListener::bind(&path).unwrap();
    let argv = ["watch", "topics/", "--from-rev", "2", "--wait-ms", "0"].map(String::from);
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&stream);
        reader.read_line(&mut String::new()).unwrap();
        // The answer is 1.5 s late unless the client hangs up first.
        stream
            .set_read_timeout(Some(Duration::from_millis(1500)))
            .unwrap();
        let _ = reader.read(&mut [0u8; 1]);
        let _ = (&stream).write_all(b"{\"exit_code\":0,\"len\":2}\nok");
    });
    let reply = connect_within(&path, call_wait(&argv))
        .and_then(|stream| exchange_once(stream, &argv, None));
    server.join().unwrap();
    assert_eq!(reply.map(|r| (r.code, r.out)), Ok((0, "ok".to_string())));
}
