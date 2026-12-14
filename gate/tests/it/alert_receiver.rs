//! The drill's stand-in receiver script under a real `sh`, as busybox `nc -lk -e` runs it: one
//! process per connection, all sharing one stderr.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use testkit::TempDir;

#[test_id(tqrs6it)]
#[test]
fn notifications_that_arrive_together_each_stay_one_whole_line() {
    let dir = TempDir::new("alert-receiver");
    let script = dir.join("receive");
    testkit::write_exe(&script, gate::alert_drill::RECEIVE);
    let (mut read, write) = std::io::pipe().unwrap();
    // Longer than a pipe's atomic write, so unguarded writers interleave.
    let bodies: Vec<String> = ('a'..='p').map(|c| c.to_string().repeat(100_000)).collect();
    let mut children: Vec<_> = bodies
        .iter()
        .map(|body| {
            let mut child = Command::new(&script)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(write.try_clone().unwrap())
                .spawn()
                .unwrap();
            let request = format!(
                "POST /hook HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let stdin = child.stdin.take().unwrap();
            (child, stdin, request)
        })
        .collect();
    drop(write);
    let reader = std::thread::spawn(move || {
        let mut heard = String::new();
        read.read_to_string(&mut heard).unwrap();
        heard
    });
    std::thread::scope(|s| {
        for (_, stdin, request) in &mut children {
            s.spawn(move || stdin.write_all(request.as_bytes()).unwrap());
        }
    });
    for (child, stdin, _) in children {
        drop(stdin);
        let mut child = child;
        assert!(child.wait().unwrap().success());
    }
    let mut heard: Vec<String> = reader.join().unwrap().lines().map(str::to_string).collect();
    heard.sort();
    let whole: Vec<String> = bodies.iter().map(|b| format!("/hook {b}")).collect(); // not a path: a request path
    assert!(
        heard == whole,
        "{} lines heard for {} notifications",
        heard.len(),
        whole.len()
    );
}
