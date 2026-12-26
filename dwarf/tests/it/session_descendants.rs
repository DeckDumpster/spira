//! The still-builder watch reads its process tree from the real process table.

use spira_test_id::test_id;
use std::io::BufRead;
use std::process::{Command, Stdio};

use dwarf::session::descendants;

#[test_id(t6r6erq)]
#[test]
fn the_walk_reaches_a_grandchild_with_its_command_line_and_leaves_out_the_agent() {
    // The pipe wakes this reader before the writer's own write is counted in its wchar, so the
    // inner shell writes to a file first: that write is counted before it announces itself.
    let dir = testkit::TempDir::new("session-descendants");
    let mut agent = Command::new("sh")
        .current_dir(dir.path())
        .args([
            "-c",
            "exec 3<&0; sh -c 'echo x >written; echo up; read x' <&3 & wait",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::BufReader::new(agent.stdout.take().unwrap())
        .read_line(&mut String::new())
        .unwrap();
    let seen = descendants(agent.id() as i32);
    drop(agent.stdin.take());
    agent.wait().unwrap();
    assert!(seen.iter().all(|p| p.pid != agent.id()), "{seen:?}");
    assert!(
        seen.iter()
            .any(|p| p.argv == "sh -c echo x >written; echo up; read x"
                && p.start > 0
                && p.wchar.is_some_and(|w| w > 0)),
        "{seen:?}"
    );
}
