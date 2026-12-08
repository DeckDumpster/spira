//! The shell script is the subject (the binary-spawning exception): the real `spira/seed.sh`
//! runs under `bash` beside an empty `conf.sh`, with a stand-in `spira-lc` first on `PATH`
//! that logs each call. The stand-in answers on stdout, where the client puts a served
//! `content` verb's answer, its failure to reach the store included.
// covers: spira/seed.sh
#[macro_use]
extern crate spira_test_id;
use std::fs;
use std::process::Command;

const SOCK: &str = "run/user/4242/spira-lc/sock";
const SLUGS: [&str; 3] = ["law-one", "law-three", "law-two"];

struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
    calls: Vec<String>,
}

/// `seed.sh args` over three statutes, with `spira-lc` answering as the shell `case` arms say.
fn seed(arms: &str, args: &[&str]) -> Ran {
    let t = testkit::TempDir::new("seed-sh");
    let d = t.path();
    for sub in ["bin", "statutes", "db/.beads"] {
        fs::create_dir_all(d.join(sub)).unwrap();
    }
    for slug in SLUGS {
        fs::write(
            d.join(format!("statutes/{slug}.txt")),
            format!("{slug} holds.\n"),
        )
        .unwrap();
    }
    let script = spira_config::resolve::checkout_root_for_process()
        .unwrap()
        .join("spira/seed.sh");
    fs::write(d.join("seed.sh"), fs::read_to_string(script).unwrap()).unwrap();
    fs::write(d.join("conf.sh"), "").unwrap();
    let log = d.join("calls.log");
    testkit::write_exe(
        d.join("bin/spira-lc"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\ncase \"$2\" in\n{arms}\nesac\n",
            log.display()
        ),
    );
    let o = Command::new("bash")
        .arg(d.join("seed.sh"))
        .args(args)
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                d.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("SPIRA_HOME", d)
        .env("SPIRA_DB", d.join("db"))
        .env("SPIRA_LC_SOCKET", SOCK)
        .output()
        .unwrap();
    Ran {
        code: o.status.code(),
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        err: String::from_utf8_lossy(&o.stderr).into_owned(),
        calls: fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect(),
    }
}

fn not_running() -> String {
    format!("*) echo 'store not running: nothing was sent; waited 4 s for {SOCK}'; exit 2 ;;")
}

fn answering(memories: &str, remember: &str) -> String {
    format!("memories) echo '{memories}' ;;\nremember) cat >/dev/null; {remember} ;;")
}

#[test_id(t7zp3bl)]
#[test]
fn a_store_that_does_not_answer_is_asked_once_and_the_refusal_quotes_it() {
    let r = seed(&not_running(), &[]);
    assert_eq!(r.code, Some(1), "{}{}", r.out, r.err);
    assert_eq!(r.calls, ["content memories --json"]);
    assert!(
        r.err
            .contains("seed: the store does not answer — store not running")
            && r.err.contains(SOCK),
        "{}",
        r.err
    );
}

#[test_id(tfo7a6w)]
#[test]
fn every_mode_refuses_when_it_cannot_tell_what_is_in_force() {
    for args in [
        &["--list"][..],
        &["--dry-run"],
        &["--force", "one"],
        &["--force", "one", "--dry-run"],
    ] {
        let r = seed(&not_running(), args);
        assert_eq!(
            (r.code, r.calls.len()),
            (Some(1), 1),
            "{args:?}: {}{}",
            r.out,
            r.err
        );
        assert!(
            r.err.contains("the store does not answer") && r.out.is_empty(),
            "{args:?}: {}{}",
            r.out,
            r.err
        );
    }
}

#[test_id(tdcadl8)]
#[test]
fn an_answer_that_is_not_the_memories_is_refused_before_any_write() {
    for reply in ["", "echo 'half an ans'"] {
        let r = seed(&format!("memories) {reply} ;;"), &[]);
        assert_eq!(
            (r.code, r.calls.len()),
            (Some(1), 1),
            "{reply:?}: {}{}",
            r.out,
            r.err
        );
        assert!(
            r.err.contains("the store does not answer") && r.err.contains(SOCK) == reply.is_empty(),
            "{reply:?}: {}",
            r.err
        );
    }
}

#[test_id(tbvbtzn)]
#[test]
fn an_empty_store_gets_every_statute() {
    let r = seed(&answering("{}", "exit 0"), &[]);
    assert_eq!(r.code, Some(0), "{}{}", r.out, r.err);
    assert!(
        r.out.contains("3 written, 0 already in force, 0 failed"),
        "{}",
        r.out
    );
    assert_eq!(r.calls.len(), 4, "{:?}", r.calls);
}

#[test_id(t2k8mtc)]
#[test]
fn a_statute_already_in_force_is_not_written_again_and_list_says_which_are_missing() {
    let held = answering(r#"{"law-one": "amended"}"#, "exit 0");
    let r = seed(&held, &[]);
    assert!(
        r.out.contains("2 written, 1 already in force, 0 failed"),
        "{}{}",
        r.out,
        r.err
    );
    assert!(
        !r.calls
            .contains(&"content remember --key law-one".to_string()),
        "{:?}",
        r.calls
    );
    let listed = seed(&held, &["--list"]);
    assert_eq!(listed.code, Some(0), "{}", listed.err);
    assert_eq!(
        listed.out.lines().filter(|l| l.ends_with(" -")).count(),
        2,
        "ready.sh counts these: {}",
        listed.out
    );
}

#[test_id(t1z9h6a)]
#[test]
fn a_forced_dry_run_names_the_overwrite_and_writes_nothing() {
    let r = seed(
        &answering(r#"{"law-one": "amended"}"#, "exit 0"),
        &["--force", "one", "--dry-run"],
    );
    assert_eq!(r.code, Some(0), "{}", r.err);
    assert!(r.out.contains("would OVERWRITE law-one"), "{}", r.out);
    assert_eq!(r.calls, ["content memories --json"]);
}

#[test_id(t8axlbr)]
#[test]
fn a_failed_write_prints_the_clients_own_answer_from_either_stream() {
    for (redirect, said) in [("", "refused on stdout"), (" >&2", "refused on stderr")] {
        let r = seed(
            &answering(
                "{}",
                &format!("printf '{said}\\nand why\\n'{redirect}; exit 3"),
            ),
            &[],
        );
        assert_eq!(r.code, Some(1), "{}", r.out);
        assert!(
            r.err.contains(&format!("    {said}\n    and why")) && !r.err.contains("no output"),
            "{}",
            r.err
        );
    }
    let silent = seed(&answering("{}", "exit 3"), &[]);
    assert!(silent.err.contains("no output"), "{}", silent.err);
}
