#[macro_use]
extern crate spira_test_id;
use std::os::unix::net::UnixListener;
use std::process::Command;

#[test_id(teo1y3f)]
#[test]
fn a_help_flag_prints_the_entry_and_never_reaches_the_socket() {
    let d = testkit::TempDir::new("help-flag");
    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    for (verb, flag) in [
        ("submit", "--help"),
        ("note", "-h"),
        ("done", "--help"),
        ("statute-check", "--help"),
        ("review", "--help"),
    ] {
        let o = Command::new(testkit::bin_exe("work"))
            .args([verb, flag])
            .current_dir(d.path())
            .env_clear()
            .env("SPIRA_WORK_BEAD_ID", "sp-abc12")
            .env("SPIRA_LC_SOCKET", &sock)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&o.stderr);
        assert_eq!(o.status.code(), Some(0), "work {verb} {flag}: {err}");
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            work::help::help(verb).unwrap(),
            "work {verb} {flag}: {err}"
        );
        assert_eq!(
            listener.accept().map(|_| ()).map_err(|e| e.kind()),
            Err(std::io::ErrorKind::WouldBlock),
            "work {verb} {flag} reached the socket"
        );
    }
}
