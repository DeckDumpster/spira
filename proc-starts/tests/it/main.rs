//! The count over real processes: each program is started as a caller starts it and is read back
//! from `/proc`. Only the kernel's notice of its exec and exit is stood in for.

#![cfg(target_os = "linux")]

#[macro_use]
extern crate spira_test_id;

#[allow(dead_code)]
#[path = "../../src/work.rs"]
mod work;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

use work::{running, Procs};

struct Marked(Vec<u32>);

impl Procs for Marked {
    fn marked(&mut self) -> Option<Vec<u32>> {
        Some(self.0.clone())
    }
    fn argv(&mut self, pid: u32) -> Option<Vec<String>> {
        work::read_argv(pid)
    }
    fn unmark(&mut self, pid: u32) {
        self.0.retain(|&p| p != pid);
    }
}

/// A program named `name` that says it has started and runs until its stdin closes.
fn start(dir: &testkit::TempDir, name: &str, args: &str) -> Child {
    let exe = dir.join(name);
    testkit::write_exe(&exe, "#!/bin/sh\necho up\nread _\n");
    let mut child = Command::new(exe)
        .args(args.split(' '))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut said)
        .unwrap();
    assert_eq!(said, "up\n");
    child
}

fn end(mut child: Child) {
    drop(child.stdin.take());
    child.wait().unwrap();
}

#[test_id(tdsno7e)]
#[test]
fn each_kind_of_work_counts_from_its_start_to_its_end() {
    let dir = testkit::TempDir::new("proc-starts-work");
    for (name, args, want) in [
        ("cargo", "build -p x", [1, 0, 0, 0]),
        ("cargo-nextest", "nextest run", [0, 1, 0, 0]),
        ("pytest", "-n 8", [0, 1, 0, 0]),
        ("docker", "build -t x .", [1, 0, 0, 0]),
        ("gate", "spira/sp-1 spira", [0, 0, 1, 0]),
        ("batcher", "cut spira", [0, 0, 0, 1]),
        ("round-vm", "run wt", [0, 0, 0, 1]),
        ("queue", "round certify b spira", [0, 0, 0, 1]),
        ("gate-worker", "0", [0; 4]),
        ("claude", "-p", [0; 4]),
    ] {
        let child = start(&dir, name, args);
        // The name the kernel matches is the one it gave this process.
        let comm =
            std::fs::read_to_string(format!("{}/{}/comm", system_paths::PROC, child.id())).unwrap();
        assert_eq!(
            work::COMMS.contains(&comm.trim_end()),
            want != [0; 4],
            "{name} runs as {comm}"
        );
        let mut marked = Marked(vec![child.id()]);
        assert_eq!(running(&mut marked), Some(want), "{name} {args}");
        end(child);
        assert_eq!(running(&mut marked), Some([0; 4]), "{name} ended");
    }
}

#[test_id(teu959y)]
#[test]
fn overlapping_work_counts_until_the_second_ends_and_a_killed_one_stops_counting() {
    let dir = testkit::TempDir::new("proc-starts-overlap");
    let first = start(&dir, "cargo", "build");
    let mut second = start(&dir, "pytest", "-q");
    let mut marked = Marked(vec![first.id(), second.id()]);
    assert_eq!(running(&mut marked), Some([1, 1, 0, 0]));
    end(first);
    assert_eq!(running(&mut marked), Some([0, 1, 0, 0]));
    second.kill().unwrap();
    second.wait().unwrap();
    assert_eq!(running(&mut marked), Some([0; 4]));
    assert_eq!(marked.0, Vec::<u32>::new());
}
