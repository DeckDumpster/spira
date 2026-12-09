//! `world hold-incoming`, `release-incoming` and `status`, as binaries, against a real
//! `spira-lc serve` and broker of their own.

#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use serde_json::Value;
use testkit::broker::Broker;
use testkit::TempDir;

/// Bounds the wait for the server's ready line, so a broken one fails instead of hanging.
const FAILSAFE: Duration = Duration::from_secs(30);

struct Rig {
    d: TempDir,
    broker: Broker,
    toml: PathBuf,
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
        for dir in ["run", "release/bin"] {
            std::fs::create_dir_all(d.path().join(dir)).unwrap();
        }
        testkit::write_exe(d.path().join("systemctl"), "#!/bin/sh\nexit 0\n");
        std::os::unix::fs::symlink(
            testkit::bin_exe("spira-lc"),
            d.path().join("release/bin/spira-lc"),
        )
        .unwrap();
        let broker = Broker::up();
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
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_SCOPED_STOP_REVIEW_SECS", "7200"),
            ],
        );
        let server = serve(&d, &toml);
        Rig {
            d,
            broker,
            toml,
            server,
        }
    }

    fn command(&self, bin: &str) -> Command {
        let d = self.d.path();
        let mut c = Command::new(testkit::bin_exe(bin));
        c.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_RELEASE", d.join("release"))
            .env(
                "SPIRA_HOME",
                spira_config::resolve::locate_home_for_process().unwrap(),
            )
            .env("SPIRA_SYSTEMCTL", d.join("systemctl"))
            .env("HOME", d.join("home"));
        c
    }

    /// Exit code, then stdout and stderr together.
    fn world(&self, args: &[&str]) -> (i32, String) {
        let out = self.command("world").args(args).output().unwrap();
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn lc(&self, words: &[&str]) -> (i32, String) {
        let argv: Vec<String> = words.iter().map(|w| w.to_string()).collect();
        let reply = spira_store::lc_call::connect_within(
            &self.d.path().join("lc.sock"),
            spira_store::lc_call::call_wait(&argv),
        )
        .and_then(|stream| spira_store::lc_call::exchange_once(stream, &argv, None))
        .unwrap_or_else(|e| panic!("{words:?}: {e:?}"));
        (reply.code, reply.text().to_string())
    }

    fn ok(&self, words: &[&str]) -> String {
        let (code, out) = self.lc(words);
        assert_eq!(code, 0, "{words:?}: {out}");
        out
    }

    fn row(&self, id: &str) -> Value {
        let out = self.ok(&["show", id]);
        serde_json::from_str::<Value>(&out).unwrap()["bead"].clone()
    }

    fn published(&self) -> Option<Value> {
        self.broker
            .retained("stop/#")
            .into_iter()
            .find(|(t, _)| t == "stop/incoming")
            .map(|(_, v)| serde_json::from_str(&v).unwrap())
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

#[test_id(thzj0wn)]
#[test]
fn release_incoming_lifts_what_the_switch_still_holds_and_names_every_row() {
    let r = Rig::new("incoming-release");
    let (code, said) = r.world(&[
        "hold-incoming",
        "--why",
        "only critical",
        "--owner",
        "op-ryn",
    ]);
    assert_eq!(code, 0, "{said}");
    let switch = r.published().expect("stop/incoming");
    assert_eq!(switch["owner"], "op-ryn");
    let since = switch["since"].as_i64().unwrap();
    // The client reads its clock before the store stamps `since`.
    let defaulted: Vec<String> = (since + 7140..=since + 7201)
        .map(spira_world::clock::utc_iso)
        .collect();
    let review_by = switch["review_by"].as_str().unwrap().to_string();
    assert!(defaulted.contains(&review_by), "{switch}");
    for id in ["sp-lift", "sp-hand", "sp-ask", "sp-unheld"] {
        r.ok(&["create-bead", id, "--ready"]);
        assert_eq!(r.row(id)["holds"], "[\"manual\"]", "{id}");
    }
    r.ok(&[
        "hold",
        "sp-hand",
        "manual",
        "--purpose",
        "sequence",
        "--reason",
        "waits on tenancy",
    ]);
    r.ok(&["hold", "sp-ask", "ask", "which one?"]);
    r.ok(&["unhold", "sp-unheld", "manual", "op"]);
    let hand = r.row("sp-hand")["manual_hold"].clone();

    let (code, said) = r.world(&["release-incoming"]);
    assert_eq!(code, 0, "{said}");
    for want in [
        "lifted sp-lift",
        "lifted sp-ask",
        "left sp-hand: re-held by hand",
        "left sp-unheld: unheld by hand",
    ] {
        assert!(said.contains(want), "{want}: {said}");
    }
    assert_eq!(r.row("sp-lift")["holds"], "[]");
    assert_eq!(r.row("sp-ask")["holds"], "[\"ask\"]");
    assert_eq!(r.row("sp-hand")["manual_hold"], hand);
    assert!(r.published().is_none(), "{said}");
    r.ok(&["create-bead", "sp-after", "--ready"]);
    assert_eq!(r.row("sp-after")["holds"], "[]", "the switch reads off");
    let (_, status) = r.world(&["status"]);
    assert!(!status.contains("incoming hold"), "{status}");
}

#[test_id(tohq3bb)]
#[test]
fn a_second_hold_incoming_is_refused_and_status_shows_the_switch_overdue_but_still_on() {
    let r = Rig::new("incoming-status");
    let (code, said) = r.world(&["hold-incoming", "--why", "freeze", "--owner", "op-ryn"]);
    assert_eq!(code, 0, "{said}");
    let (_, status) = r.world(&["status"]);
    assert!(
        status.contains("incoming hold ON owner=op-ryn") && !status.contains("OVERDUE"),
        "{status}"
    );
    let (code, said) = r.world(&["hold-incoming", "--why", "again"]);
    assert_eq!(code, 1, "{said}");
    for want in ["set by op-ryn at 20", "world release-incoming"] {
        assert!(said.contains(want), "{want}: {said}");
    }
    r.world(&["release-incoming"]);

    let (code, said) = r.world(&[
        "hold-incoming",
        "--why",
        "stale",
        "--review-by",
        "2020-01-02T03:04:05Z",
    ]);
    assert_eq!(code, 0, "{said}");
    r.ok(&["create-bead", "sp-a", "--ready"]);
    let (_, status) = r.world(&["status"]);
    for want in [
        "incoming hold ON owner=concierge",
        "review-by 2020-01-02T03:04:05Z",
        "holding 1",
        "stale",
        "OVERDUE",
    ] {
        assert!(status.contains(want), "{want}: {status}");
    }
    r.ok(&["create-bead", "sp-b", "--ready"]);
    assert_eq!(r.row("sp-b")["holds"], "[\"manual\"]", "no clock lifts it");
}

#[test_id(tniv53n)]
#[test]
fn the_incoming_verbs_take_only_named_arguments() {
    let r = Rig::new("incoming-args");
    for args in [
        &["hold-incoming"][..],
        &["hold-incoming", "freeze"],
        &["hold-incoming", "--why", "w", "--bogus", "x"],
        &["release-incoming", "now"],
    ] {
        let (code, said) = r.world(args);
        assert_eq!(code, 64, "{args:?}: {said}");
    }
    r.ok(&["create-bead", "sp-a", "--ready"]);
    assert_eq!(r.row("sp-a")["holds"], "[]");
}
