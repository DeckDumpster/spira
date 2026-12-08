#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::process::Command;

/// The argv of a request head, with or without the request id a write carries.
fn argv_of(head: &str) -> Vec<String> {
    let head: serde_json::Value = serde_json::from_str(head).unwrap();
    serde_json::from_value(if head.is_array() {
        head
    } else {
        head["argv"].clone()
    })
    .unwrap()
}

#[test_id(tc86068)]
#[test]
fn the_binary_judges_a_bound_verb_by_the_configured_prefix_and_a_lane_verb_by_none() {
    let d = testkit::TempDir::new("id-prefix");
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
            sent.push(argv_of(&line));
            stream
                .write_all(b"{\"exit_code\":0,\"len\":2}\nok")
                .unwrap();
        }
        sent
    });
    let zz = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_ID_PREFIX", "zz"),
            ("SPIRA_LC_SOCKET", sock.to_str().unwrap()),
        ],
    );
    let blank = d.path().join("blank-prefix.toml");
    std::fs::write(&blank, "[spira]\nid_prefix = \"\"\n").unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let work = |layers: String, args: &[&str]| {
        let o = Command::new(testkit::bin_exe("work"))
            .args(args)
            .current_dir(d.path())
            .env_clear()
            .env("SPIRA_HOME", &home)
            .env("SPIRA_TOML", layers)
            .env("SPIRA_WORK_BEAD_ID", "zz-b1")
            .env("SPIRA_RUNE", "builder")
            .env("PATH", system_paths::SYSTEM_PATH_MIN)
            .output()
            .unwrap();
        (
            o.status.code(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
        )
    };
    let zz_only = zz.display().to_string();
    let emptied = format!("{zz_only}:{}", blank.display());

    let (code, err) = work(zz_only.clone(), &["show"]);
    assert_eq!(code, Some(0), "{err}");
    let (_, review) = work(zz_only, &["review"]);
    assert!(
        review.contains("git diff"),
        "review got past its show request: {review}"
    );
    for verb in ["show", "review"] {
        let (code, err) = work(emptied.clone(), &[verb]);
        assert_eq!(code, Some(work::CANNOT_TELL), "{verb}: {err}");
        assert!(err.contains("spira.id_prefix"), "{verb}: {err}");
    }
    let (code, err) = work(emptied, &["read", "zz-other1"]);
    assert_eq!(code, Some(0), "{err}");

    drop(UnixStream::connect(&sock).unwrap());
    let sent = store.join().unwrap();
    assert_eq!(
        sent[..2],
        [vec!["work", "zz-b1", "show"], vec!["work", "zz-b1", "show"]]
    );
    assert_eq!(
        sent[2..],
        [vec![
            "work",
            "zz-b1",
            "read",
            "zz-other1",
            "--actor",
            "builder"
        ]],
        "neither refusal reached the socket"
    );
}
