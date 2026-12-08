//! A submit on a branch that changes the round image setup is an ordinary submit.

#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn write(dir: &Path, path: &str, text: &str) {
    let at = dir.join(path);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, text).unwrap();
}

#[test_id(ttmkrud)]
#[test]
fn a_submit_touching_the_round_image_setup_sends_the_forge_nothing() {
    let d = testkit::TempDir::new("submit-image");
    let repo = d.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    write(
        &repo,
        ".github/workflows/round-ami-build.yml",
        "on: workflow_dispatch\n",
    );
    write(&repo, "round-vm/ami-setup.sh", "true\n");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    // The landing ref: without one it resolves to the checked-out branch and the diff is empty.
    git(&repo, &["update-ref", "refs/remotes/origin/main", "main"]);
    git(
        &repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    git(&repo, &["checkout", "-q", "-b", "spira/zz-b1"]);
    write(&repo, "round-vm/ami-setup.sh", "false\n");
    git(
        &repo,
        &["commit", "-q", "-am", "zz-b1: change the image setup"],
    );

    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    // A forge read is answered with a green run, so a submit that asks ends at once; a
    // connection that sends nothing ends the store.
    let store = std::thread::spawn(move || {
        let mut sent = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).unwrap() == 0 {
                break;
            }
            let head: serde_json::Value = serde_json::from_str(&line).unwrap();
            let argv: Vec<String> = serde_json::from_value(if head.is_array() {
                head
            } else {
                head["argv"].clone()
            })
            .unwrap();
            let body = if argv.iter().any(|a| a == "ami-at") {
                "success 9 cand\n"
            } else {
                "ok"
            };
            sent.push(argv.join(" "));
            write!(stream, "{{\"exit_code\":0,\"len\":{}}}\n{body}", body.len()).unwrap();
        }
        sent
    });
    let toml = spira_config::process::fixture_toml(
        d.path(),
        &[
            ("SPIRA_ID_PREFIX", "zz"),
            ("SPIRA_LC_SOCKET", sock.to_str().unwrap()),
        ],
    );
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let o = Command::new(testkit::bin_exe("work"))
        .arg("submit")
        .current_dir(&repo)
        .env_clear()
        .env("HOME", d.path())
        .env("SPIRA_HOME", &home)
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_WORK_BEAD_ID", "zz-b1")
        .env("SPIRA_RUNE", "builder")
        .env("PATH", system_paths::SYSTEM_PATH_MIN)
        .output()
        .unwrap();
    drop(UnixStream::connect(&sock).unwrap());
    let sent = store.join().unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert_eq!(o.status.code(), Some(0), "{said}\n{sent:?}");
    assert!(
        sent.iter().any(|r| r.starts_with("work zz-b1 submit ")),
        "the submit never reached the store: {sent:?}\n{said}"
    );
    assert!(!sent.iter().any(|r| r.contains("forge ami-")), "{sent:?}");
}
