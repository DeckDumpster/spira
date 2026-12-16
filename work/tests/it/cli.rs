use std::io::{BufRead, BufReader, Write};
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

#[test_id(tkwyil9)]
#[test]
fn checks_list_names_the_testenv_image_fence_of_this_trees_gate_steps() {
    let d = testkit::TempDir::new("work-checks-list");
    let steps = std::fs::read_to_string(testkit::manifest_dir().join("../gate.steps")).unwrap();
    std::fs::write(d.path().join("gate.steps"), steps).unwrap();
    let git = Command::new("git")
        .args(["init", "-q"])
        .current_dir(d.path())
        .status()
        .unwrap();
    assert!(git.success());
    let o = work(&d, &[], &["checks", "--list"]);
    let said = String::from_utf8_lossy(&o.stdout);
    assert_eq!(
        o.status.code(),
        Some(0),
        "{said} {}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(said.contains("fence-testenv-image"), "{said}");
}

#[test_id(tmg4vzh)]
#[test]
fn the_ledger_command_the_gaps_line_prints_reaches_the_socket_with_no_bead_bound() {
    let d = testkit::TempDir::new("work-ledger-read");
    let sock = d.path().join("lc.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let (sent, got) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        sent.send(line).unwrap();
        let out = "the ledger";
        let head =
            serde_json::json!({"exit_code": 0, "len": out.len(), "err_len": 0, "read_ended": true});
        (&stream)
            .write_all(format!("{head}\n{out}").as_bytes())
            .unwrap();
    });
    let command = bead::source_check::ledger_command("sp-r");
    let args: Vec<&str> = command.split(' ').skip(1).collect();
    let home = testkit::manifest_dir().join("../spira");
    let complete = std::fs::read_to_string(home.join("testlib/complete.toml")).unwrap();
    let declared = format!("lc_socket = \"{}\"", sock.display());
    let toml = d.path().join("config.toml");
    std::fs::write(&toml, complete.replace("lc_socket = \"\"", &declared)).unwrap();
    let env = [
        ("SPIRA_HOME", home.as_path()),
        ("SPIRA_TOML", toml.as_path()),
    ];
    let o = work(&d, &env, &args);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("the ledger"),
        "{err}"
    );
    let line = got.try_recv().unwrap();
    assert!(
        line.contains(r#""work","-","source-verdict","show","sp-r","--actor""#),
        "{line}"
    );
}

#[test_id(t5vr2ha)]
#[test]
fn a_submit_that_changes_the_brief_is_told_to_drop_the_change_and_submit() {
    let d = testkit::TempDir::new("work-brief");
    let repo = d.path().join("spira");
    std::fs::create_dir(&repo).unwrap();
    testkit::git(&repo, &["init", "-q", "-b", "work"]);
    testkit::git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    testkit::git(&repo, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let head = "refs/remotes/origin/HEAD";
    testkit::git(&repo, &["symbolic-ref", head, "refs/remotes/origin/main"]);
    testkit::git(&repo, &["checkout", "-q", "-b", "spira/sp-x"]);
    std::fs::create_dir(repo.join(".spira")).unwrap();
    std::fs::write(repo.join(".spira/product.md"), "## Purpose\nx\n").unwrap();
    testkit::git(&repo, &["add", "-A"]);
    testkit::git(&repo, &["commit", "-qm", "sp-x: the brief"]);
    let toml = spira_config::process::fixture_toml(d.path(), &[]);
    let home = spira_config::process::spira_home();
    let path = std::path::PathBuf::from(std::env::var_os("PATH").unwrap());
    let env = [
        ("PATH", path.as_path()),
        ("SPIRA_HOME", home.as_path()),
        ("SPIRA_TOML", toml.as_path()),
        ("SPIRA_WORK_BEAD_ID", std::path::Path::new("sp-x")),
    ];
    let mut c = Command::new(testkit::bin_exe("work"));
    c.arg("submit").current_dir(&repo).env_clear().envs(env);
    let o = c.output().unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(3), "{err}");
    assert!(
        err.contains("drop the change to `.spira/product.md` from the branch and submit"),
        "{err}"
    );
    assert!(
        err.contains("the steward updates Surfaces after the change lands"),
        "{err}"
    );
    assert!(!err.contains("in an ask"), "{err}");
}
