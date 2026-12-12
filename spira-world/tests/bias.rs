//! The `bias` program as a binary, against a real `spira-lc serve` of its own.

#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use testkit::TempDir;

/// Bounds the wait for the server's ready line, so a broken one fails instead of hanging.
const FAILSAFE: Duration = Duration::from_secs(30);

struct Rig {
    d: TempDir,
    toml: std::path::PathBuf,
    server: Child,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

impl Rig {
    fn new(name: &str) -> Rig {
        let d = TempDir::new(name);
        for dir in ["run", "home", "release/bin"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
        }
        std::os::unix::fs::symlink(
            testkit::bin_exe("spira-lc"),
            d.path().join("release/bin/spira-lc"),
        )
        .unwrap();
        let at = |p: &str| d.path().join(p).display().to_string();
        let toml = spira_config::process::fixture_toml(
            d.path(),
            &[
                ("SPIRA_WORKSPACES", &d.path().display().to_string()),
                ("SPIRA_RUN", &at("run")),
                ("SPIRA_MAIL", &at("mail")),
                ("SPIRA_LC_STORE_PATH", &at("control.db")),
                ("SPIRA_LC_SOCKET", &at("lc.sock")),
                ("SPIRA_RUNTIME_SOCKET", &at("no-scheduler")),
                ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
                ("SPIRA_METRICS_ENDPOINT", ""),
            ],
        );
        let server = serve(&d, &toml);
        Rig { d, toml, server }
    }

    /// Exit code, stdout, stderr of `bias args` run as the session `rune`, if any.
    fn bias(&self, rune: Option<&str>, args: &[&str]) -> (i32, String, String) {
        let d = self.d.path();
        let mut c = Command::new(testkit::bin_exe("bias"));
        c.args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_RELEASE", d.join("release"))
            .env(
                "SPIRA_HOME",
                spira_config::resolve::locate_home_for_process().unwrap(),
            )
            .env("HOME", d.join("home"));
        if let Some(r) = rune {
            c.env("SPIRA_RUNE", r);
        }
        let out = c.output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

fn serve(d: &TempDir, toml: &std::path::Path) -> Child {
    drop(
        state_store_sqlite::SqliteBackend::open(
            &d.path().join("control.db"),
            state_store_sqlite::Options {
                max_read_ms: testkit::LOADED_HOST_MAX_READ_MS,
                ..Default::default()
            },
        )
        .unwrap(),
    );
    let mut child = Command::new(testkit::bin_exe("spira-lc"))
        .arg("serve")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("SPIRA_TOML", toml)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::locate_home_for_process().unwrap(),
        )
        .env("SPIRA_RELEASE", d.path().join("release"))
        .env("HOME", d.path().join("home"))
        .stderr(Stdio::piped())
        .spawn()
        .expect("spira-lc serve runs");
    let lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let (tx, stderr) = channel();
    std::thread::spawn(move || lines.map_while(Result::ok).for_each(|l| drop(tx.send(l))));
    let mut said = Vec::new();
    loop {
        match stderr.recv_timeout(FAILSAFE) {
            Ok(l) if l.contains(" ready after ") => return child,
            Ok(l) => said.push(l),
            Err(e) => panic!("the server never became ready ({e}): {}", said.join("\n")),
        }
    }
}

#[test_id(t7ak6ui)]
#[test]
fn show_lists_the_rules_in_order_then_rest_and_says_no_bias_with_no_row() {
    let r = Rig::new("bias-show");
    assert_eq!(
        r.bias(None, &["show"]),
        (0, "no bias\n".into(), String::new())
    );

    let (code, out, err) = r.bias(
        Some("builder"),
        &["set", "issues:spira", "request:sp-6w66a7"],
    );
    assert_eq!(code, 0, "{err}");
    let (_, shown, _) = r.bias(None, &["show"]);
    let lines: Vec<&str> = shown.lines().collect();
    assert_eq!(
        lines[..4],
        [
            "issues:spira: matched 0, claimable 0, longest wait none",
            "request:sp-6w66a7: matched 0, claimable 0, longest wait none",
            "rest: matched 0, claimable 0, longest wait none",
            "next claim: none"
        ],
        "{shown}"
    );
    assert!(lines[4].starts_with("set by builder at "), "{shown}");
    assert_eq!(out, shown, "set answers what show would");

    assert_eq!(r.bias(None, &["clear"]).0, 0);
    assert_eq!(r.bias(None, &["show"]).1, "no bias\n");
}

#[test_id(tz1cppx)]
#[test]
fn set_refuses_a_flag_naming_the_setter_and_records_the_sessions_own_identity() {
    let r = Rig::new("bias-owner");
    let (code, _, err) = r.bias(Some("builder"), &["set", "--owner", "x", "label:a"]);
    assert_eq!(code, 64);
    assert!(err.contains("unknown flag \"--owner\""), "{err}");
    assert_eq!(
        r.bias(None, &["show"]).1,
        "no bias\n",
        "nothing was written"
    );

    r.bias(Some("builder"), &["set", "label:a"]);
    assert!(r.bias(None, &["show"]).1.contains("set by builder at "));
}

#[test_id(thb8mm4)]
#[test]
fn a_malformed_rule_is_refused_by_name_with_the_store_exit() {
    let r = Rig::new("bias-refuse");
    let (code, _, err) = r.bias(None, &["set", "issue:spira"]);
    assert_eq!(code, 3, "the store's refusal exit");
    assert!(err.contains("issue:spira"), "{err}");
}
