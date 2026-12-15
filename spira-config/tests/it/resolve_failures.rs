//! `spira_config_resolve_failures` counts a config that cannot be read, never a `get` of a key
//! that is not set. Each case runs the real binary against a listener standing in for the
//! metrics endpoint. A run counts only against the config the installed scheduler unit names,
//! so each run pins the config file it names as that one.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::mpsc;

const METRIC: &[u8] = b"spira_config_resolve_failures";
const DONE: &str = "/done"; // not a path: the request target of the listener's end marker

fn repo() -> PathBuf {
    spira_config::resolve::checkout_root_for_process().unwrap()
}

fn home() -> PathBuf {
    spira_config::resolve::locate_home_for_process().unwrap()
}

struct Run {
    out: Output,
    /// One entry per push that carried the counter, as the bytes of its body.
    counted: Vec<Vec<u8>>,
}

impl Run {
    fn counted_for(&self, operation: &str) -> usize {
        self.counted
            .iter()
            .filter(|b| labelled(b, operation))
            .count()
    }
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.out.stderr).into_owned()
    }
}

/// The protobuf encoding of the attribute `operation = <value>`.
fn labelled(body: &[u8], value: &str) -> bool {
    let key = b"operation";
    let mut needle = vec![0x0a, key.len() as u8];
    needle.extend_from_slice(key);
    needle.extend_from_slice(&[0x12, value.len() as u8 + 2, 0x0a, value.len() as u8]);
    needle.extend_from_slice(value.as_bytes());
    contains(body, &needle)
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn serve(conn: TcpStream) -> Option<(String, Vec<u8>)> {
    let mut reader = BufReader::new(conn.try_clone().ok()?);
    let mut request = String::new();
    reader.read_line(&mut request).ok()?;
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if line.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                length = v.trim().parse().ok()?;
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    let mut conn = conn;
    let _ = conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    Some((request.split(' ').nth(1)?.to_string(), body))
}

/// Runs `spira-config args` with the metrics endpoint pointed at a listener this call holds.
/// The listener answers connections in order, so the done marker is only seen after every
/// push the process made.
fn run(args: &[&str], extra_env: &[(&str, String)]) -> Run {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut bodies = vec![];
        for conn in listener.incoming().flatten() {
            let Some((path, body)) = serve(conn) else {
                continue;
            };
            if path == DONE {
                break;
            }
            bodies.push(body);
        }
        tx.send(bodies).unwrap();
    });
    let units = testkit::TempDir::new("rf-units");
    let production = args.iter().rev().find(|a| a.ends_with(".toml"));
    if let Some(file) = production {
        let dir = units.path().join("systemd/user");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("spira-runtime-prod.service"),
            format!(
                "[Service]\nEnvironment=SPIRA_TOML={file}\nExecStart=rel/bin/spira-runtime serve\n"
            ),
        )
        .unwrap();
    }
    let mut cmd = Command::new(testkit::bin_exe("spira-config"));
    cmd.env_clear()
        .env("XDG_CONFIG_HOME", units.path())
        .env("SPIRA_HOME", home())
        .env("SPIRA_METRICS_ENDPOINT", &addr)
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd.output().unwrap();
    let mut done = TcpStream::connect(&addr).unwrap();
    write!(
        done,
        "POST {DONE} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let _ = done.read(&mut [0; 64]);
    let bodies = rx.recv().unwrap();
    handle.join().unwrap();
    Run {
        out,
        counted: bodies.into_iter().filter(|b| contains(b, METRIC)).collect(),
    }
}

fn resolve_env() -> Vec<(&'static str, String)> {
    vec![
        ("SPIRA_HOME", home().to_string_lossy().into_owned()),
        ("SPIRA_REPO", repo().to_string_lossy().into_owned()),
    ]
}

fn conf_d() -> String {
    home().join("conf.d").to_string_lossy().into_owned()
}

fn write(d: &testkit::TempDir, name: &str, text: &str) -> String {
    let p = d.path().join(name);
    std::fs::write(&p, text).unwrap();
    p.to_string_lossy().into_owned()
}

const VALID: &str = "[spira]\nid_prefix = \"sp\"\ninstance = \"fixture\"\n";
const BASIC_STRING_BREAK: &str = "[spira]\ninstance = \"C:\\path\"\n";

#[test_id(tp0k3x1)]
#[test]
fn a_get_of_a_key_that_is_not_set_exits_non_zero_silently_and_is_not_counted() {
    let d = testkit::TempDir::new("rf-unset");
    let file = write(&d, "spira.toml", VALID);
    let r = run(&["get", "spira.no_such_key", &file], &[]);
    assert!(!r.out.status.success());
    assert!(r.out.stdout.is_empty());
    assert!(r.out.stderr.is_empty(), "{}", r.stderr());
    assert_eq!(r.counted.len(), 0, "an unset key was counted as a failure");
}

#[test_id(tp0k3x2)]
#[test]
fn a_get_of_a_key_that_is_set_prints_it_and_is_not_counted() {
    let d = testkit::TempDir::new("rf-set");
    let file = write(&d, "spira.toml", VALID);
    let r = run(&["get", "spira.instance", &file], &[]);
    assert!(r.out.status.success());
    assert_eq!(String::from_utf8_lossy(&r.out.stdout).trim(), "fixture");
    assert_eq!(r.counted.len(), 0);
}

#[test_id(tp0k3x3)]
#[test]
fn a_config_that_cannot_be_parsed_is_counted_once_under_each_verb() {
    let d = testkit::TempDir::new("rf-parse");
    let file = write(&d, "spira.toml", BASIC_STRING_BREAK);
    let cases: [(&[&str], &str, &str); 4] = [
        (&["get", "spira.instance"], "get", "spira-config: "),
        (&["validate"], "validate", "spira-config: "),
        (&["export", "--sh"], "export", "spira-config: "),
        (&["resolve", "--sh"], "resolve", "spira-config resolve: "),
    ];
    let conf_d = conf_d();
    for (args, op, prefix) in cases {
        let mut argv: Vec<&str> = args.to_vec();
        if op == "resolve" {
            argv.extend(["--conf-d", &conf_d]);
        }
        argv.push(&file);
        let env = if op == "resolve" {
            resolve_env()
        } else {
            vec![]
        };
        let r = run(&argv, &env);
        assert!(!r.out.status.success(), "{op}");
        assert!(r.stderr().contains(prefix), "{op}: {}", r.stderr());
        assert_eq!(r.counted.len(), 1, "{op}");
        assert_eq!(r.counted_for(op), 1, "{op}");
    }
}

#[test_id(tp0k3x4)]
#[test]
fn a_resolve_over_a_file_missing_a_required_key_is_counted() {
    let d = testkit::TempDir::new("rf-undeclared");
    let file = write(&d, "spira.toml", "[spira]\nid_prefix = \"sp\"\n");
    let r = run(
        &["resolve", "--sh", "--conf-d", &conf_d(), &file],
        &resolve_env(),
    );
    assert!(!r.out.status.success());
    assert!(
        r.stderr().contains("spira-config resolve: "),
        "{}",
        r.stderr()
    );
    assert_eq!(r.counted.len(), 1);
    assert_eq!(r.counted_for("resolve"), 1);
}

#[test_id(tp0k3x5)]
#[test]
fn a_get_of_a_file_that_does_not_exist_is_counted() {
    let d = testkit::TempDir::new("rf-missing");
    let file = d.path().join("absent.toml").to_string_lossy().into_owned();
    let r = run(&["get", "spira.instance", &file], &[]);
    assert!(!r.out.status.success());
    assert_eq!(r.counted.len(), 1);
    assert_eq!(r.counted_for("get"), 1);
}

#[test_id(tgxkx1s)]
#[test]
fn a_get_running_with_no_scheduler_and_a_get_with_no_path_are_not_counted() {
    let sock = testkit::TempDir::new("rf-nosock");
    let sock = sock.path().join("none.sock").to_string_lossy().into_owned();
    let running = run(
        &["get", "--running", "spira.no_such_key"],
        &[("SPIRA_RUNTIME_SOCKET", sock)],
    );
    assert!(!running.out.status.success());
    assert_eq!(running.counted.len(), 0);
    let bare = run(&["get"], &[]);
    assert!(!bare.out.status.success());
    assert_eq!(bare.counted.len(), 0);
}

#[test_id(tp0k3x7)]
#[test]
fn the_operation_matcher_tells_one_verb_from_another() {
    let d = testkit::TempDir::new("rf-matcher");
    let file = write(&d, "spira.toml", BASIC_STRING_BREAK);
    let r = run(&["get", "spira.instance", &file], &[]);
    assert_eq!(r.counted_for("get"), 1);
    assert_eq!(r.counted_for("resolve"), 0);
    assert_eq!(r.counted_for("validate"), 0);
}
