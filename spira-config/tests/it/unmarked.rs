//! `spira-config unmarked` and `mark`: the pass that settles each live value nobody is
//! recorded as having written, through the binary the operator runs.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Command, Output};

/// One key at its literal default, one off it, and one whose default is procedural.
const LAYER: &str = "[spira]\nmax_dwarves = 4\nmax_live_dwarves = 9\nczar_outcome_mins = 7\n";
const AT_DEFAULT: &str = "spira.max_dwarves";
const OFF_DEFAULT: &str = "spira.max_live_dwarves";
const PROCEDURAL: &str = "spira.czar_outcome_mins";
const LISTED: &str = "spira.max_live_dwarves live=9 shipped=2\n";

struct Fixture {
    d: testkit::TempDir,
    toml: PathBuf,
}

fn fixture(tag: &str) -> Fixture {
    let d = testkit::TempDir::new(tag);
    let toml = d.path().join("base.toml");
    std::fs::write(&toml, LAYER).unwrap();
    Fixture { d, toml }
}

fn run(spec: &str, args: &[&str]) -> Output {
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    Command::new(testkit::bin_exe("spira-config"))
        .env_clear()
        .env("SPIRA_HOME", home)
        .env("SPIRA_TOML", spec)
        .args(args)
        .output()
        .unwrap()
}

fn ok(spec: &str, args: &[&str]) -> String {
    let out = run(spec, args);
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// Asserts a refusal that printed no answer and says each of `naming`.
fn refused(spec: &str, args: &[&str], naming: &[&str]) {
    let out = run(spec, args);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{args:?}");
    assert!(out.stdout.is_empty(), "{args:?}");
    for part in naming {
        assert!(err.contains(part), "{args:?}: {err} lacks {part}");
    }
}

impl Fixture {
    fn spec(&self) -> &str {
        self.toml.to_str().unwrap()
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.toml).unwrap()
    }

    fn writer(&self, key: &str) -> String {
        ok(self.spec(), &["writer", key]).trim().to_string()
    }
}

#[test_id(tf531lg)]
#[test]
fn unmarked_lists_only_the_unrecorded_key_off_its_literal_default() {
    let f = fixture("unmarked-list");
    assert_eq!(ok(f.spec(), &["unmarked"]), LISTED);
    assert_eq!(f.text(), LAYER, "listing writes nothing");
}

#[test_id(tm0hatt)]
#[test]
fn a_key_somebody_is_recorded_as_writing_is_not_listed() {
    let f = fixture("unmarked-recorded");
    ok(f.spec(), &["set", OFF_DEFAULT, "9", f.spec()]);
    assert_eq!(ok(f.spec(), &["unmarked"]), "");
}

#[test_id(tjv1ue5)]
#[test]
fn mark_mine_records_the_operator_and_leaves_the_value() {
    let f = fixture("mark-mine");
    ok(f.spec(), &["mark", OFF_DEFAULT, "mine"]);
    assert_eq!(f.writer(OFF_DEFAULT), "operator");
    assert_eq!(f.text(), LAYER);
    assert_eq!(ok(f.spec(), &["unmarked"]), "");
}

#[test_id(tp3urt0)]
#[test]
fn mark_stale_sets_the_shipped_value_and_records_program() {
    let f = fixture("mark-stale");
    ok(f.spec(), &["mark", OFF_DEFAULT, "stale"]);
    assert_eq!(ok(f.spec(), &["get", OFF_DEFAULT]), "2\n");
    assert_eq!(f.writer(OFF_DEFAULT), "program");
    assert_eq!(ok(f.spec(), &["unmarked"]), "");
}

#[test_id(tia5s6n)]
#[test]
fn the_layer_in_force_is_the_one_listed_and_marked() {
    let f = fixture("mark-layers");
    let over = f.d.path().join("override.toml");
    std::fs::write(&over, "[spira]\nmax_live_dwarves = 11\n").unwrap();
    let spec = format!("{}:{}", f.spec(), over.display());
    assert_eq!(
        ok(&spec, &["unmarked"]),
        "spira.max_live_dwarves live=11 shipped=2\n"
    );
    ok(&spec, &["mark", OFF_DEFAULT, "stale"]);
    assert_eq!(ok(&spec, &["get", OFF_DEFAULT]), "2\n");
    assert_eq!(ok(&spec, &["writer", OFF_DEFAULT]), "program\n");
    assert_eq!(f.text(), LAYER, "the shadowed layer is left alone");
}

#[test_id(t6kyg96)]
#[test]
fn mark_refuses_a_key_that_has_a_record_or_no_literal_default_or_no_value() {
    let f = fixture("mark-refusals");
    ok(f.spec(), &["mark", AT_DEFAULT, "mine"]);
    for choice in ["mine", "stale"] {
        refused(
            f.spec(),
            &["mark", AT_DEFAULT, choice],
            &[AT_DEFAULT, "operator"],
        );
        refused(
            f.spec(),
            &["mark", PROCEDURAL, choice],
            &[PROCEDURAL, "no literal shipped default"],
        );
        refused(
            f.spec(),
            &["mark", "repo.fixture.mode", choice],
            &["repo.fixture.mode", "no literal shipped default"],
        );
        refused(
            f.spec(),
            &["mark", "spira.queue_batch_max", choice],
            &["spira.queue_batch_max", "not set"],
        );
    }
    refused(f.spec(), &["mark", OFF_DEFAULT, "theirs"], &["mine|stale"]);
    assert_eq!(f.text(), LAYER);
    assert_eq!(f.writer(PROCEDURAL), "none");
    assert_eq!(f.writer(OFF_DEFAULT), "none");
}

#[test_id(t50thfi)]
#[test]
fn an_unreadable_layer_or_record_is_an_error_naming_it_not_an_empty_list() {
    let f = fixture("unmarked-unreadable");
    let over = f.d.path().join("override.toml");
    std::fs::write(&over, [0xff, 0xfe]).unwrap();
    let spec = format!("{}:{}", f.spec(), over.display());
    refused(&spec, &["unmarked"], &[over.to_str().unwrap()]);
    refused(
        &spec,
        &["mark", OFF_DEFAULT, "mine"],
        &[over.to_str().unwrap()],
    );

    let record = spira_config::writers::record_path(&f.toml);
    std::fs::write(&record, "not json").unwrap();
    refused(f.spec(), &["unmarked"], &[record.to_str().unwrap()]);
}

/// The first line the control socket receives while `args` runs: the verb's request, or the
/// test's own `done`, sent after it exits.
fn first_request(f: &Fixture, sock: &std::path::Path, args: &[&str]) -> String {
    let listener = UnixListener::bind(sock).unwrap();
    let served = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&stream).read_line(&mut line).unwrap();
        let _ = writeln!(&stream, r#"{{"exit_code":0,"len":0}}"#);
        line
    });
    ok(f.spec(), args);
    let done = UnixStream::connect(sock);
    if let Ok(mut done) = done {
        let _ = writeln!(done, "done");
    }
    served.join().unwrap().trim().to_string()
}

#[test_id(t42imaq)]
#[test]
fn only_a_stale_ruling_tells_the_running_scheduler() {
    for (ruling, heard) in [
        ("mine", "done"),
        ("stale", r#"["scheduler","repin","SPIRA_MAX_LIVE_DWARVES"]"#),
    ] {
        let mut f = fixture(&format!("mark-scheduler-{ruling}"));
        f.toml = f.d.path().join("spira.toml");
        let sock = f.d.path().join("s.sock");
        // Finding the socket takes a complete config.
        spira_config::process::fixture_toml(
            f.d.path(),
            &[
                ("SPIRA_RUNTIME_SOCKET", sock.to_str().unwrap()),
                ("SPIRA_MAX_LIVE_DWARVES", "9"),
            ],
        );
        assert_eq!(
            first_request(&f, &sock, &["mark", OFF_DEFAULT, ruling]),
            heard,
            "{ruling}"
        );
    }
}
