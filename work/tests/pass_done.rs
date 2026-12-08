#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Command;

#[test_id(tbaow1y)]
#[test]
fn the_client_names_its_own_session_and_takes_no_argument_of_the_callers() {
    let d = testkit::TempDir::new("pass-done-client");
    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    // Answers every request with "ok"; a connection that sends nothing ends it.
    let store = std::thread::spawn(move || {
        let mut sent = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).unwrap() == 0 {
                break;
            }
            let head: serde_json::Value = serde_json::from_str(&line).unwrap();
            let argv = if head.is_array() {
                head.clone()
            } else {
                head["argv"].clone()
            };
            sent.push(serde_json::from_value::<Vec<String>>(argv).unwrap());
            stream
                .write_all(b"{\"exit_code\":0,\"len\":2}\nok")
                .unwrap();
        }
        sent
    });
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[("SPIRA_LC_SOCKET", sock.to_str().unwrap())],
    );
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let work = |session: Option<&str>, args: &[&str]| {
        let mut c = Command::new(testkit::bin_exe("work"));
        c.args(args)
            .current_dir(d.path())
            .env_clear()
            .env("SPIRA_HOME", &home)
            .env("SPIRA_TOML", &toml)
            .env("SPIRA_RUNE", "groomer")
            .env("PATH", system_paths::SYSTEM_PATH_MIN);
        if let Some(s) = session {
            c.env("SPIRA_DWARF", s);
        }
        let o = c.output().unwrap();
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };

    let (code, err) = work(Some("brokkr"), &["pass-done"]);
    assert_eq!(code, Some(0), "{err}");
    let (code, err) = work(None, &["pass-done"]);
    assert_ne!(code, Some(0), "{err}");
    assert!(err.contains("SPIRA_DWARF"), "{err}");
    let (code, err) = work(Some("brokkr"), &["pass-done", "--session", "eitri"]);
    assert_ne!(code, Some(0), "{err}");

    drop(UnixStream::connect(&sock).unwrap());
    assert_eq!(
        store.join().unwrap(),
        [[
            "work",
            "-",
            "pass-done",
            "--session",
            "brokkr",
            "--actor",
            "groomer"
        ]],
        "the two refused calls sent nothing"
    );
}
