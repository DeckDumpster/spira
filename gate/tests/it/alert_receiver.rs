//! The drill's stand-in receiver, as the drill runs it: the binary `gate` carries.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::time::Duration;
use testkit::TempDir;

/// Posts arriving while the receiver is not scheduled, as on a loaded host, are all taken. The
/// receiver is stopped, so that they are all waiting on it at once whatever the host is doing.
#[test_id(tqrs6it)]
#[test]
fn posts_that_arrive_together_are_all_taken_and_each_stays_one_whole_line() {
    let dir = TempDir::new("alert-receiver");
    // Copied by another process, so no fork in this one carries a write descriptor on what is run.
    let (written, binary) = (dir.join("written"), dir.join("stand-in"));
    std::fs::write(&written, gate::alert_drill::RECEIVER).unwrap();
    let copied = Command::new("install")
        .args(["-m", "755"])
        .args([&written, &binary])
        .status();
    assert!(copied.unwrap().success());
    let mut child = Command::new(&binary)
        .arg("0")
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let first = lines.next().unwrap().unwrap();
    let port = first.strip_prefix("listening ").unwrap().parse().unwrap();
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let signal = |s| unsafe { libc::kill(child.id() as libc::pid_t, s) };

    // Longer than a pipe's atomic write, so unguarded writers interleave.
    let bodies: Vec<String> = ('a'..='p').map(|c| c.to_string().repeat(100_000)).collect();
    assert_eq!(signal(libc::SIGSTOP), 0);
    let connections: Vec<TcpStream> = bodies
        .iter()
        .map(|_| {
            TcpStream::connect_timeout(&address, Duration::from_secs(5))
                .expect("a post that arrives beside others is queued")
        })
        .collect();
    assert_eq!(signal(libc::SIGCONT), 0);
    let reader = std::thread::spawn(move || {
        let mut heard: Vec<String> = lines.take(16).map(Result::unwrap).collect();
        heard.sort();
        heard
    });
    std::thread::scope(|s| {
        for (mut connection, body) in connections.into_iter().zip(&bodies) {
            s.spawn(move || {
                let head = format!(
                    "POST /hook HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                connection.write_all(head.as_bytes()).unwrap();
                connection.write_all(body.as_bytes()).unwrap();
                let mut answer = String::new();
                connection.read_to_string(&mut answer).unwrap();
                assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
            });
        }
    });
    let heard = reader.join().unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let whole: Vec<String> = bodies.iter().map(|b| format!("/hook {b}")).collect(); // not a path: a request path
    assert!(heard == whole, "{} lines heard", heard.len());
}
