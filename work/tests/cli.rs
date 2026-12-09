#[macro_use]
extern crate spira_test_id;
use std::os::unix::net::UnixListener;
use std::process::{Command, Output};

fn work(dir: &testkit::TempDir, env: &[(&str, &std::path::Path)], args: &[&str]) -> Output {
    let mut c = Command::new(testkit::bin_exe("work"));
    c.args(args).current_dir(dir.path()).env_clear();
    for (k, v) in env {
        c.env(k, v);
    }
    c.output().unwrap()
}

#[test_id(t3hemos)]
#[test]
fn a_help_flag_prints_the_entry_and_never_reaches_the_socket() {
    let d = testkit::TempDir::new("work-help");
    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let o = work(&d, &[("SPIRA_LC_SOCKET", &sock)], &["submit", "--help"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&o.stdout).starts_with("### work submit"));
    assert_eq!(
        listener.accept().map(|_| ()).map_err(|e| e.kind()),
        Err(std::io::ErrorKind::WouldBlock)
    );
}

#[test_id(tngb234)]
#[test]
fn no_verb_exits_cannot_tell_with_the_usage() {
    let d = testkit::TempDir::new("work-usage");
    let o = work(&d, &[], &[]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("usage: work <verb>"));
}
