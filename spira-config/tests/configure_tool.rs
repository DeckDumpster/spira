//! `spira/configure.sh` is the subject, so the script itself runs under `bash`, with the built
//! `spira-config` on `PATH`. No shell suite may grow.

#[macro_use]
extern crate spira_test_id;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Fresh {
    dir: testkit::TempDir,
    out: PathBuf,
}

fn fresh_box() -> Fresh {
    let dir = testkit::TempDir::new("configure-tool");
    let out = dir.path().join("spira.toml");
    Fresh { dir, out }
}

const GATE_CAP: (&str, &str) = ("CONFIGURE_GATE_TARGET_CAP_MIB", "55555");
const FLUSH: (&str, &str) = ("CONFIGURE_METRICS_FLUSH_MINUTES", "7");
/// The two keys with no registered default, both answered.
const ANSWERED: &[(&str, &str)] = &[GATE_CAP, FLUSH];

fn script() -> PathBuf {
    testkit::manifest_dir().parent().unwrap().join("spira/configure.sh")
}

/// `program` with nothing inherited from this process and the box's own homes.
fn in_box(b: &Fresh, program: &str, env: &[(&str, &str)]) -> Command {
    let d = b.dir.path();
    let tool = testkit::bin_exe("spira-config");
    let mut c = Command::new(program);
    c.env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", tool.parent().unwrap().display()))
        .env("HOME", d.join("home"))
        .env("XDG_CONFIG_HOME", d.join("config"))
        .env("XDG_DATA_HOME", d.join("data"))
        .env("CONFIGURE_OUT", &b.out)
        .envs(env.iter().copied());
    c
}

/// Runs the script with no TTY on stdin.
fn configure(b: &Fresh, args: &[&str], env: &[(&str, &str)]) -> Output {
    in_box(b, "bash", env).arg(script()).args(args).stdin(Stdio::null()).output().unwrap()
}

fn assert_written(b: &Fresh, gate_cap: &str, flush: &str) {
    let (doc, _) = spira_config::load_strict(&b.out).expect("what configure writes the reader accepts");
    assert_eq!(spira_config::get_path(&doc, "spira.gate_target_cap_mib").as_deref(), Some(gate_cap));
    assert_eq!(spira_config::get_path(&doc, "spira.metrics_flush_minutes").as_deref(), Some(flush));
}

const GATE_CAP_NAMES: [&str; 3] = ["SPIRA_GATE_TARGET_CAP_MIB", "CONFIGURE_GATE_TARGET_CAP_MIB", "--gate-target-cap-mib"];
const FLUSH_NAMES: [&str; 3] = ["SPIRA_METRICS_FLUSH_MINUTES", "CONFIGURE_METRICS_FLUSH_MINUTES", "--metrics-flush-minutes"];

/// Runs with the output in a directory that does not exist yet, and requires a refusal that
/// names every `missing` key, no `answered` one, and has made not even that directory.
fn assert_refuses_for(env: &[(&str, &str)], missing: &[[&str; 3]], answered: &[[&str; 3]]) {
    let mut b = fresh_box();
    let parent = b.dir.path().join("not-yet");
    b.out = parent.join("spira.toml");
    let o = configure(&b, &[], env);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    for names in missing {
        let line = err.lines().find(|l| l.starts_with("configure: ERROR:") && l.contains(names[0]));
        let line = line.unwrap_or_else(|| panic!("no refusal line for {}: {err}", names[0]));
        assert!(names.iter().all(|n| line.contains(n)), "{names:?} not all in {line}");
    }
    for name in answered.iter().flatten() {
        assert!(!err.contains(name), "an answered key is named, {name}: {err}");
    }
    assert!(!parent.exists(), "a refused run must write nothing");
}

// covers: UC-config-store-preflight-07
#[test_id(t38nym8)]
#[test]
fn without_a_tty_both_unanswered_keys_are_named_and_nothing_is_written() {
    assert_refuses_for(&[], &[GATE_CAP_NAMES, FLUSH_NAMES], &[]);
}

// covers: UC-config-store-preflight-07
#[test_id(ted6l53)]
#[test]
fn without_a_tty_an_unset_flush_interval_is_the_only_key_named() {
    assert_refuses_for(&[GATE_CAP], &[FLUSH_NAMES], &[GATE_CAP_NAMES]);
}

// covers: UC-config-store-preflight-07
#[test_id(tu1kh0b)]
#[test]
fn without_a_tty_an_unset_gate_cap_is_the_only_key_named() {
    assert_refuses_for(&[FLUSH], &[GATE_CAP_NAMES], &[FLUSH_NAMES]);
}

// covers: UC-config-store-preflight-07
#[test_id(t26rlvm)]
#[test]
fn a_gate_cap_given_empty_is_refused_and_writes_no_config() {
    assert_refuses_for(&[(GATE_CAP.0, ""), FLUSH], &[GATE_CAP_NAMES], &[FLUSH_NAMES]);
}

// covers: UC-config-store-preflight-07
#[test_id(tg0t9ja)]
#[test]
fn the_flags_alone_answer_both_undefaulted_keys() {
    let b = fresh_box();
    let o = configure(&b, &["--gate-target-cap-mib", "44444", "--metrics-flush-minutes", "9"], &[]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_written(&b, "44444", "9");
}

/// Runs the script on a pseudo-terminal, typing each reply once its prompt has been drawn,
/// and returns everything drawn up to the script's exit status or ten idle seconds.
fn on_a_pty(b: &Fresh, replies: &[(&str, &str)]) -> String {
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    let (mut master, mut slave) = (0, 0);
    let size = libc::winsize { ws_row: 50, ws_col: 160, ws_xpixel: 0, ws_ypixel: 0 };
    assert_eq!(unsafe { libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &size) }, 0);
    let dup = |fd| Stdio::from(unsafe { OwnedFd::from_raw_fd(libc::dup(fd)) });
    let dir = |name: &str| b.dir.path().join(name).display().to_string();
    let (prod, dolt) = (dir("prod"), dir("dolt"));
    // Every other trap key is answered, so only the keys under test prompt.
    let others = [
        ("CONFIGURE_PROD", prod.as_str()),
        ("CONFIGURE_MAX_DWARVES", "3"),
        ("CONFIGURE_MAX_LIVE_DWARVES", "5"),
        ("CONFIGURE_LOOM_ADDR", "127.0.0.1:7301"),
        ("CONFIGURE_DOLT_DATA", dolt.as_str()),
    ];
    let mut c = in_box(b, "bash", &others);
    c.args(["-c", r#"bash "$0"; echo "exit=$?""#]).arg(script()).stdin(dup(slave)).stdout(dup(slave)).stderr(dup(slave));
    let _child = testkit::ChildGuard::spawn(&mut c);
    drop(c);
    unsafe { libc::close(slave) };
    let mut tty = unsafe { std::fs::File::from_raw_fd(master) };
    let (mut seen, mut buf) = (String::new(), [0u8; 8192]);
    let (mut replies, mut idle) = (replies.iter().peekable(), 0);
    while idle < 100 && !seen.contains("exit=") {
        let mut p = libc::pollfd { fd: master, events: libc::POLLIN, revents: 0 };
        if unsafe { libc::poll(&mut p, 1, 100) } > 0 {
            match tty.read(&mut buf) {
                Ok(n) if n > 0 => seen.push_str(&String::from_utf8_lossy(&buf[..n])),
                _ => break,
            }
        } else {
            idle += 1;
        }
        if let Some((_, reply)) = replies.next_if(|(prompt, _)| seen.contains(prompt)) {
            tty.write_all(format!("{reply}\n").as_bytes()).unwrap();
        }
    }
    seen
}

// covers: UC-config-store-preflight-07
#[test_id(t9e6pjr)]
#[test]
fn on_a_tty_the_typed_answers_to_both_prompts_are_written() {
    let b = fresh_box();
    let seen = on_a_pty(&b, &[("SPIRA_GATE_TARGET_CAP_MIB", "33333"), ("SPIRA_METRICS_FLUSH_MINUTES", "11")]);
    assert!(seen.contains("exit=0"), "{seen}");
    assert_written(&b, "33333", "11");
}

// covers: UC-config-store-preflight-07
#[test_id(t571jra)]
#[test]
fn on_a_tty_an_empty_answer_is_refused_and_writes_no_config() {
    let b = fresh_box();
    let seen = on_a_pty(&b, &[("SPIRA_GATE_TARGET_CAP_MIB", ""), ("SPIRA_METRICS_FLUSH_MINUTES", "11")]);
    assert!(seen.contains("exit=1"), "{seen}");
    assert!(seen.contains("configure: ERROR: SPIRA_GATE_TARGET_CAP_MIB"), "{seen}");
    assert!(!b.out.exists(), "a refused run must write no config");
}

fn assert_refused(b: &Fresh, o: &Output) {
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(1), "{err}");
    assert!(err.contains("SPIRA_DOLT_DATA"), "{err}");
    assert!(!b.out.exists(), "a refused run must write no config");
}

// covers: UC-config-store-preflight-07
#[test_id(t47gv8f)]
#[test]
fn an_empty_dolt_data_variable_is_refused_and_writes_no_config() {
    let b = fresh_box();
    let o = configure(&b, &[], &[GATE_CAP, FLUSH, ("CONFIGURE_DOLT_DATA", "")]);
    assert_refused(&b, &o);
}

// covers: UC-config-store-preflight-07
#[test_id(tthwsot)]
#[test]
fn an_empty_dolt_data_flag_is_refused_and_writes_no_config() {
    let b = fresh_box();
    let o = configure(&b, &["--dolt-data", ""], ANSWERED);
    assert_refused(&b, &o);
}

// covers: UC-config-store-preflight-07
#[test_id(tga4dpm)]
#[test]
fn an_unset_dolt_data_without_a_tty_takes_the_directory_under_the_data_home() {
    let b = fresh_box();
    let o = configure(&b, &[], ANSWERED);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let (doc, _) = spira_config::load_strict(&b.out).expect("what configure writes the reader accepts");
    let want = b.dir.path().join("data/spira/dolt").display().to_string();
    assert_eq!(spira_config::get_path(&doc, "spira.dolt_data"), Some(want));
    assert_written(&b, GATE_CAP.1, FLUSH.1);
}
