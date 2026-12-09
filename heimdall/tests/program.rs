//! The built `spira-heimdall` against a store that holds a gate red streak and a broker, with no
//! scheduler running: its control socket does not exist.

#[macro_use]
extern crate spira_test_id;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<Vec<String>>>>;

const STOP: &str = "stop-the-fixture";

fn gate_section() -> String {
    let row = |bead: &str| {
        serde_json::json!({"bead": bead, "status": "FAIL", "reason": "branch-red", "red_unit": "u", "red_line": "l"})
    };
    serde_json::json!({"section": {"status": {"recent_runs": [
        {"repo": "planted", "rows": [row("sp-c"), row("sp-b"), row("sp-a")]}
    ]}}})
    .to_string()
}

fn answer(argv: &[String]) -> String {
    match argv.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["condition", "list", ..] => r#"{"conditions":[]}"#.to_string(),
        ["section", "get", "Gate/gate"] => gate_section(),
        _ => "{}".to_string(),
    }
}

/// A store on `path` that answers the verbs a pass makes and records each call, until it is
/// asked to stop.
fn store(path: &Path) -> (Calls, std::thread::JoinHandle<()>) {
    let listener = UnixListener::bind(path).unwrap();
    let calls: Calls = Arc::default();
    let seen = calls.clone();
    let server = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut head = String::new();
            if reader.read_line(&mut head).unwrap() == 0 {
                continue;
            }
            let request: serde_json::Value = serde_json::from_str(head.trim()).unwrap();
            let argv: Vec<String> =
                serde_json::from_value(request.get("argv").unwrap_or(&request).clone()).unwrap();
            if let Some(len) = request["len"].as_u64() {
                let mut body = vec![0; len as usize];
                reader.read_exact(&mut body).unwrap();
            }
            if argv.first().map(String::as_str) == Some(STOP) {
                return;
            }
            let out = answer(&argv);
            seen.lock().unwrap().push(argv);
            write!(
                stream,
                "{{\"exit_code\":0,\"len\":{}}}\n{out}",
                out.len()
            )
            .unwrap();
        }
    });
    (calls, server)
}

fn stop(path: &Path, server: std::thread::JoinHandle<()>) {
    let mut stream = std::os::unix::net::UnixStream::connect(path).unwrap();
    writeln!(stream, "[\"{STOP}\"]").unwrap();
    server.join().unwrap();
}

#[test_id(tqqmz85)]
#[test]
fn a_gate_red_streak_is_raised_and_its_alarm_published_with_the_scheduler_down() {
    let dir = testkit::TempDir::new("heimdall-program");
    let broker = testkit::broker::Broker::up();
    let lc = dir.join("lc.sock");
    let (calls, server) = store(&lc);
    let absent_scheduler = dir.join("runtime-control.sock");
    let toml = spira_config::process::fixture_toml(
        &dir,
        &[
            ("SPIRA_RUN", dir.to_str().unwrap()),
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
            ("SPIRA_LC_SOCKET", lc.to_str().unwrap()),
            ("SPIRA_RUNTIME_SOCKET", absent_scheduler.to_str().unwrap()),
            ("SPIRA_HEIMDALL_CONFIRM", "1"),
            ("SPIRA_HEIMDALL_RED_STREAK", "3"),
        ],
    );
    assert!(!absent_scheduler.exists(), "no scheduler is running");
    let release = dir.join("release");
    std::fs::create_dir_all(release.join("bin")).unwrap();
    testkit::write_exe(release.join("bin/spira-lc"), "exit 1\n");

    let out = Command::new(testkit::bin_exe("spira-heimdall"))
        .arg("pass")
        .env_clear()
        .env("SPIRA_TOML", &toml)
        .env("SPIRA_RELEASE", &release)
        .env(
            "SPIRA_HOME",
            spira_config::resolve::checkout_root_for_process()
                .unwrap()
                .join("spira"),
        )
        .output()
        .unwrap();
    stop(&lc, server);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let sets: Vec<Vec<String>> = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c[..2] == ["condition", "set"])
        .cloned()
        .collect();
    assert_eq!(sets.len(), 1, "{sets:?}");
    assert_eq!(sets[0][2], "gate-red-streak/planted");
    assert!(sets[0].contains(&"--owner".into()) && sets[0].contains(&"heimdall".into()));

    let alarms = broker.retained("alarm/#");
    assert_eq!(alarms.len(), 1, "{alarms:?}");
    assert!(alarms[0].0.contains("gate-red-streak"), "{alarms:?}");
    assert!(alarms[0].1.contains("red"), "{alarms:?}");

    let carried: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("heimdall.state.json")).unwrap())
            .unwrap();
    assert_eq!(carried["keys"]["gate-red-streak/planted"]["phase"], "firing");
}
