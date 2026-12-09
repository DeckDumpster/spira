//! `SysProc` on real processes: pipes, deadlines and the process group it owns.
//! Exception to law-a-unit-test-calls-no-binary: spawning `sh` is the code under test.

use runtime::ports::{Proc, ProcSpec, SysProc};
use std::time::Duration;

fn spec(script: &str) -> ProcSpec {
    ProcSpec {
        prog: "sh".into(),
        args: vec!["-c".into(), script.into()],
        stdin: vec![],
        deadline: Duration::from_secs(10),
    }
}

#[test_id(t6ttohn)]
#[test]
fn a_program_writing_past_the_pipe_buffer_on_stdout_is_not_reported_as_a_missed_deadline() {
    let out = SysProc.run(&spec("head -c 300000 /dev/zero")).unwrap();
    assert_eq!(out.stdout.len(), 300_000);
    assert_eq!(out.code, Some(0));
}

#[test_id(tq1mk3m)]
#[test]
fn a_program_writing_past_the_pipe_buffer_on_stderr_is_not_reported_as_a_missed_deadline() {
    let out = SysProc
        .run(&spec("head -c 300000 /dev/zero >&2; echo done"))
        .unwrap();
    assert_eq!(out.stderr.len(), 300_000);
    assert_eq!(out.stdout, b"done\n");
}

#[test_id(tzrb5xa)]
#[test]
fn a_program_that_outlives_its_deadline_is_killed_and_named() {
    let mut s = spec("sleep 30");
    s.deadline = Duration::from_millis(200);
    let e = SysProc.run(&s).unwrap_err();
    assert!(e.contains("exceeded"), "{e}");
}

#[test_id(twwahes)]
#[test]
fn a_missed_deadline_kills_the_childs_whole_process_group() {
    let dir = testkit::TempDir::new("sys-proc-group");
    let file = dir.join("pid");
    let mut s = spec(&format!("sleep 300 & echo $! > '{}'; wait", file.display()));
    s.deadline = Duration::from_millis(300);
    let e = SysProc.run(&s).unwrap_err();
    assert!(e.contains("exceeded"), "{e}");
    let pid = std::fs::read_to_string(&file).unwrap();
    assert!(
        testkit::gone(pid.trim().parse().expect("the script reported a pid")),
        "backgrounded sleep {pid} survived the deadline"
    );
}

#[test_id(t0dh7vp)]
#[test]
fn a_child_that_exits_while_a_background_process_holds_its_pipes_returns_its_status_and_output() {
    let out = SysProc.run(&spec("sleep 300 & echo started")).unwrap();
    assert_eq!(out.code, Some(0));
    assert_eq!(out.stdout, b"started\n");
}

#[test_id(t67oj3r)]
#[test]
fn what_an_exited_child_left_running_in_its_group_is_killed() {
    let out = SysProc.run(&spec("sleep 300 & echo $!; exit 3")).unwrap();
    assert_eq!(out.code, Some(3));
    let pid = String::from_utf8(out.stdout).unwrap();
    assert!(
        testkit::gone(pid.trim().parse().expect("the script reported a pid")),
        "backgrounded sleep {pid} outlived the call"
    );
}

#[test_id(tc4e6ia)]
#[test]
fn a_setsid_holder_of_the_pipes_survives_and_does_not_turn_the_exit_into_an_error() {
    let dir = testkit::TempDir::new("sys-proc-setsid");
    let file = dir.join("pid").display().to_string();
    // sh exits only once the holder has written its pid, so it has left the group before the group is killed.
    let mut s = spec(&format!("setsid sh -c 'echo $$ > {file}; exec sleep 300' & while [ ! -s {file} ]; do sleep 0.01; done; echo started; exit 3"));
    s.deadline = Duration::from_secs(2);
    let result = SysProc.run(&s);
    // Succeeds only if the holder is still there to be killed.
    let survived = SysProc
        .run(&spec(&format!("kill -9 $(cat {file})")))
        .unwrap()
        .code
        == Some(0);
    let out = result.unwrap();
    assert_eq!(
        (out.code, out.stdout.as_slice()),
        (Some(3), b"started\n".as_slice())
    );
    assert!(survived, "the setsid holder did not outlive the call");
}

#[test_id(tpw1mkk)]
#[test]
fn a_systemctl_call_counts_the_timeout_it_starts() {
    use runtime::systemctl::SystemctlUnits;
    use runtime::units::{UnitHandle, Units};
    let (_, got) = spira_config::bounded::counting(|| {
        SystemctlUnits::new("true").start_installed(&UnitHandle::named("x.service"))
    });
    assert_eq!(got.get("timeout"), Some(&1), "{got:?}");
}

#[test_id(trtw63c)]
#[test]
fn a_deadline_error_says_when_the_stopped_program_printed_nothing() {
    let mut s = spec("exec sleep 30");
    s.deadline = Duration::from_millis(200);
    let e = SysProc.run(&s).unwrap_err();
    assert!(e.contains("printed nothing on stderr"), "{e}");
}
