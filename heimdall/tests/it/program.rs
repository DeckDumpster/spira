//! The built `spira-heimdall` against a store that holds a gate red streak and a broker, with no
//! scheduler running: its control socket does not exist.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<Vec<String>>>>;

const STOP: &str = "stop-the-fixture";

fn gate_section() -> String {
    let row = |bead: &str| serde_json::json!({"bead": bead, "status": "FAIL", "reason": "branch-red", "red_unit": "u", "red_line": "l"});
    serde_json::json!({"section": {"status": {"recent_runs": [
        {"repo": "planted", "rows": [row("sp-c"), row("sp-b"), row("sp-a")]}
    ]}}})
    .to_string()
}

fn answer(argv: &[String]) -> String {
    match argv
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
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
            write!(stream, "{{\"exit_code\":0,\"len\":{}}}\n{out}", out.len()).unwrap();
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
    assert_eq!(
        carried["keys"]["gate-red-streak/planted"]["phase"],
        "firing"
    );
}

/// The resident program against a store and a scheduler that answer from one shared world, and
/// that hold a `watch` until the test moves something.
mod resident {
    use super::*;
    use std::process::Stdio;
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
    use std::sync::Condvar;
    use std::time::Duration;

    const GATE_KEY: &str = "telemetry/sections/Gate/gate";
    const JOURNAL_KEY: &str = "runtime/state/dead-holder-reclaim/wake";
    const FAR: u64 = 4_102_444_800;
    const CAP: Duration = Duration::from_secs(60); // clock-safe: caps a wait for the program's own line

    #[derive(Default)]
    struct World {
        calls: Vec<Vec<String>>,
        gate: Vec<serde_json::Value>,
        tasks: Vec<serde_json::Value>,
        events: Vec<(u64, String)>,
        stopped: bool,
    }

    type Shared = Arc<(Mutex<World>, Condvar)>;

    fn red_rows() -> Vec<serde_json::Value> {
        ["sp-c", "sp-b", "sp-a"]
            .iter()
            .map(|b| serde_json::json!({"bead": b, "status": "FAIL", "reason": "branch-red", "red_unit": "u", "red_line": "l"}))
            .collect()
    }

    fn reply(stream: &mut std::os::unix::net::UnixStream, out: &str) {
        let _ = write!(stream, "{{\"exit_code\":0,\"len\":{}}}\n{out}", out.len());
    }

    fn handle(world: Shared, mut stream: std::os::unix::net::UnixStream) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        if reader.read_line(&mut head).unwrap_or(0) == 0 {
            return;
        }
        let request: serde_json::Value = serde_json::from_str(head.trim()).unwrap();
        let argv: Vec<String> =
            serde_json::from_value(request.get("argv").unwrap_or(&request).clone()).unwrap();
        if let Some(len) = request["len"].as_u64() {
            let mut body = vec![0; len as usize];
            reader.read_exact(&mut body).unwrap();
        }
        let (lock, cv) = &*world;
        let mut w = lock.lock().unwrap();
        w.calls.push(argv.clone());
        cv.notify_all();
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let out = match argv.as_slice() {
            ["condition", "list", ..] => r#"{"conditions":[]}"#.to_string(),
            ["section", "get", "Gate/gate"] => {
                serde_json::json!({"section": {"status": {"recent_runs": [
                    {"repo": "planted", "rows": w.gate}
                ]}}})
                .to_string()
            }
            ["scheduler", "status"] => serde_json::json!({"tasks": w.tasks}).to_string(),
            ["watch", .., "--from-rev", from, "--wait-ms", _] => {
                let head = w.events.last().map_or(0, |e| e.0);
                let from: u64 = from.parse().unwrap();
                if from > head {
                    format!("{{\"future_rev\":{{\"rev\":{from},\"head\":{head}}}}}")
                } else {
                    while !w.stopped && w.events.last().map_or(0, |e| e.0) <= from {
                        w = cv.wait(w).unwrap();
                    }
                    let heard: Vec<_> = w
                        .events
                        .iter()
                        .filter(|e| e.0 > from)
                        .map(|e| serde_json::json!({"key": e.1}))
                        .collect();
                    serde_json::json!({"events": heard, "through": w.events.last().map_or(0, |e| e.0)}).to_string()
                }
            }
            _ => "{}".to_string(),
        };
        drop(w);
        reply(&mut stream, &out);
    }

    fn serve_on(world: &Shared, path: &Path) {
        let listener = UnixListener::bind(path).unwrap();
        let world = world.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (world, stream) = (world.clone(), stream.unwrap());
                std::thread::spawn(move || handle(world, stream));
            }
        });
    }

    struct Fixture {
        dir: testkit::TempDir,
        world: Shared,
        broker: testkit::broker::Broker,
        toml: std::path::PathBuf,
        release: std::path::PathBuf,
    }

    impl Fixture {
        fn new(declare: &[(&str, &str)]) -> Fixture {
            let dir = testkit::TempDir::new("heimdall-resident");
            let broker = testkit::broker::Broker::up();
            let world: Shared = Arc::default();
            let (lc, control) = (dir.join("lc.sock"), dir.join("runtime-control.sock"));
            serve_on(&world, &lc);
            serve_on(&world, &control);
            let mut pairs = vec![
                ("SPIRA_RUN", dir.to_str().unwrap()),
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_LC_SOCKET", lc.to_str().unwrap()),
                ("SPIRA_RUNTIME_SOCKET", control.to_str().unwrap()),
                ("SPIRA_HEIMDALL_CONFIRM", "2"),
                ("SPIRA_HEIMDALL_RED_STREAK", "3"),
                ("SPIRA_HEIMDALL_BROKER_SECS", "3600"),
                ("SPIRA_HEIMDALL_SIGHT_SECS", "120"),
                ("SPIRA_HEIMDALL_PASS_STALE", "300"),
                ("SPIRA_HEIMDALL_STILL_SECS", "600"),
                ("SPIRA_HEIMDALL_FACTS_SECS", "700"),
            ];
            for (k, v) in declare {
                pairs.retain(|(pk, _)| pk != k);
                pairs.push((k, v));
            }
            let toml = spira_config::process::fixture_toml(&dir, &pairs);
            let release = dir.join("release");
            std::fs::create_dir_all(release.join("bin")).unwrap();
            testkit::write_exe(release.join("bin/spira-lc"), "exit 1\n");
            std::fs::create_dir_all(dir.join("dwarf")).unwrap();
            Fixture {
                dir,
                world,
                broker,
                toml,
                release,
            }
        }

        fn serve(&self) -> Serve {
            let mut cmd = Command::new(testkit::bin_exe("spira-heimdall"));
            cmd.arg("serve")
                .env_clear()
                .env("SPIRA_TOML", &self.toml)
                .env("SPIRA_RELEASE", &self.release)
                .env(
                    "SPIRA_HOME",
                    spira_config::resolve::checkout_root_for_process()
                        .unwrap()
                        .join("spira"),
                )
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            let mut child = testkit::ChildGuard::spawn(&mut cmd);
            let (stdout, _) = child.pipes();
            let (tx, lines) = channel();
            std::thread::spawn(move || {
                for l in BufReader::new(stdout.unwrap())
                    .lines()
                    .map_while(Result::ok)
                {
                    if tx.send(l).is_err() {
                        return;
                    }
                }
            });
            Serve {
                _child: child,
                lines,
            }
        }

        fn state(&self) -> Vec<u8> {
            std::fs::read(self.dir.join("heimdall.state.json")).unwrap_or_default()
        }

        fn count(&self, verb: &[&str]) -> usize {
            self.world
                .0
                .lock()
                .unwrap()
                .calls
                .iter()
                .filter(|c| c.len() >= verb.len() && c[..verb.len()] == *verb)
                .count()
        }

        /// Waits for the number of calls beginning `verb` to reach `n`.
        fn until(&self, verb: &[&str], n: usize) {
            let (lock, cv) = &*self.world;
            let mut w = lock.lock().unwrap();
            let deadline = std::time::Instant::now() + CAP; // clock-safe: caps the wait for the program's call
            while w
                .calls
                .iter()
                .filter(|c| c.len() >= verb.len() && c[..verb.len()] == *verb)
                .count()
                < n
            {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                assert!(!left.is_zero(), "no {verb:?} call #{n}: {:?}", w.calls);
                w = cv.wait_timeout(w, left).unwrap().0;
            }
        }

        fn happen(&self, key: &str) {
            let (lock, cv) = &*self.world;
            let mut w = lock.lock().unwrap();
            let rev = w.events.last().map_or(0, |e| e.0) + 1;
            w.events.push((rev, key.to_string()));
            cv.notify_all();
        }

        fn stop(&self) {
            let (lock, cv) = &*self.world;
            lock.lock().unwrap().stopped = true;
            cv.notify_all();
        }
    }

    struct Serve {
        _child: testkit::ChildGuard,
        lines: Receiver<String>,
    }

    impl Serve {
        /// The next line the program prints, parsed: when it will next look and why.
        fn settled(&self) -> (Option<u64>, String) {
            let line = match self.lines.recv_timeout(CAP) {
                Ok(l) => l,
                Err(RecvTimeoutError::Timeout) => panic!("the program printed nothing"),
                Err(RecvTimeoutError::Disconnected) => panic!("the program ended"),
            };
            let rest = line
                .strip_prefix("settled next=")
                .unwrap_or_else(|| panic!("{line}"));
            let (next, why) = rest.split_once(" why=").unwrap_or((rest, ""));
            (next.parse().ok(), why.to_string())
        }

        /// The two looks a start makes: the one that reads, and the one after the store's watch
        /// has named the revision it holds from.
        fn started(&self) -> Option<u64> {
            let first = self.settled().0;
            assert_eq!(self.settled().0, first);
            first
        }

        fn silent(&self) {
            assert_eq!(
                self.lines.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Empty)
            );
        }
    }

    /// A broker that answers what a publisher waits on, and counts the connections.
    fn counting_broker(path: &Path) -> Arc<std::sync::atomic::AtomicUsize> {
        use std::sync::atomic::Ordering;
        let listener = UnixListener::bind(path).unwrap();
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = connects.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let stream = stream.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || answer_mqtt(stream));
            }
        });
        connects
    }

    /// Answers the packets a publisher waits on, by their framing and not by where a read ends:
    /// CONNECT, a QoS 1 PUBLISH, a ping. Anything else is read and left unanswered.
    fn answer_mqtt(mut stream: std::os::unix::net::UnixStream) {
        loop {
            let mut head = [0u8; 1];
            if stream.read_exact(&mut head).is_err() {
                return;
            }
            let (mut len, mut shift) = (0usize, 0);
            loop {
                let mut b = [0u8; 1];
                if stream.read_exact(&mut b).is_err() {
                    return;
                }
                len |= usize::from(b[0] & 0x7f) << shift;
                shift += 7;
                if b[0] & 0x80 == 0 {
                    break;
                }
            }
            let mut body = vec![0u8; len];
            if stream.read_exact(&mut body).is_err() {
                return;
            }
            let reply: Option<Vec<u8>> = match head[0] >> 4 {
                1 => Some(vec![0x20, 0x03, 0x00, 0x00, 0x00]),
                3 if head[0] >> 1 & 3 == 1 => {
                    let topic = usize::from(body[0]) << 8 | usize::from(body[1]);
                    Some(vec![0x40, 0x02, body[2 + topic], body[3 + topic]])
                }
                12 => Some(vec![0xd0, 0x00]),
                14 => return,
                _ => None,
            };
            if let Some(reply) = reply {
                if stream.write_all(&reply).is_err() {
                    return;
                }
            }
        }
    }

    fn status_row(next_due_ms: u64) -> serde_json::Value {
        serde_json::json!({"name": spira_config::scheduler_link::SENTINEL_TASK, "mode": "act", "next_due_at": next_due_ms, "last_outcome": "succeeded"})
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    }

    #[test_id(tr8e2ky)]
    #[test]
    fn an_idle_host_arms_no_deadline_and_a_runtime_turn_that_moved_nothing_costs_no_store_call_and_no_write(
    ) {
        let fx = Fixture::new(&[]);
        fx.world.0.lock().unwrap().tasks = vec![
            serde_json::json!({"name": spira_config::scheduler_link::SENTINEL_TASK, "mode": "act", "next_due_at": null}),
        ];
        let program = fx.serve();
        assert_eq!(program.started(), None);
        let (state, lists, gates, statuses) = (
            fx.state(),
            fx.count(&["condition", "list"]),
            fx.count(&["section", "get"]),
            fx.count(&["scheduler", "status"]),
        );
        assert!(!state.is_empty());
        fx.happen(JOURNAL_KEY);
        fx.until(&["scheduler", "status"], statuses + 1);
        fx.stop();
        assert_eq!(fx.state(), state);
        assert_eq!(fx.count(&["condition", "list"]), lists);
        assert_eq!(fx.count(&["section", "get"]), gates);
        program.silent();
    }

    #[test_id(tw3j9pn)]
    #[test]
    fn a_still_file_written_arms_a_look_at_its_since_plus_still_secs() {
        let fx = Fixture::new(&[]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        std::fs::write(fx.dir.join("hold-sp-x.pid"), std::process::id().to_string()).unwrap();
        std::fs::write(
            fx.dir.join("dwarf/sp-x.still"),
            format!(r#"{{"since":{FAR},"command":"make","command_secs":3}}"#),
        )
        .unwrap();
        assert_eq!(
            program.settled(),
            (Some((FAR + 600) * 1000 + 1000), "still:sp-x".to_string())
        );
        fx.stop();
    }

    #[test_id(tk5x7bq)]
    #[test]
    fn a_sentinel_owing_a_wake_arms_a_look_at_that_wake_plus_pass_stale() {
        let fx = Fixture::new(&[]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        fx.world.0.lock().unwrap().tasks = vec![status_row(FAR * 1000)];
        fx.happen(JOURNAL_KEY);
        assert_eq!(
            program.settled(),
            (Some((FAR + 300) * 1000 + 1000), "sentinel".to_string())
        );
        fx.stop();
    }

    #[test_id(tn2d6vz)]
    #[test]
    fn a_facts_run_arms_a_look_at_its_since_plus_facts_secs() {
        let fx = Fixture::new(&[]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        fx.world.0.lock().unwrap().tasks = vec![serde_json::json!({
            "name": "some-task", "mode": "act", "next_due_at": null,
            "facts_unavailable": {"since": FAR * 1000, "turns": 3, "why": "no read"}
        })];
        fx.happen(JOURNAL_KEY);
        assert_eq!(
            program.settled(),
            (
                Some((FAR + 700) * 1000 + 1000),
                "facts:some-task".to_string()
            )
        );
        fx.stop();
    }

    #[test_id(tb9m4cs)]
    #[test]
    fn a_halt_stamp_created_is_looked_at_then_and_a_runtime_turn_that_moved_nothing_is_not() {
        let fx = Fixture::new(&[]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        let lists = fx.count(&["condition", "list"]);
        std::fs::write(fx.dir.join("world.halted"), "").unwrap();
        assert_eq!(program.settled().0, None);
        assert_eq!(fx.count(&["condition", "list"]), lists + 1);
        fx.stop();
    }

    #[test_id(tp6h1ua)]
    #[test]
    fn a_gate_row_written_is_a_first_sighting_and_the_second_look_a_sight_period_on_raises_it() {
        let fx = Fixture::new(&[("SPIRA_HEIMDALL_SIGHT_SECS", "1")]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        let (before, gets) = (now_ms(), fx.count(&["section", "get"]));
        fx.world.0.lock().unwrap().gate = red_rows();
        fx.happen(GATE_KEY);
        let (next, why) = program.settled();
        let after = now_ms();
        assert_eq!(why, "sighting:gate-red-streak/planted");
        assert!(
            (before + 1000..=after + 1000).contains(&next.unwrap()),
            "{next:?} not a sight period after {before}..{after}"
        );
        assert!(fx.count(&["section", "get"]) > gets);
        assert_eq!(fx.count(&["condition", "set"]), 0);
        fx.until(&["condition", "set"], 1);
        fx.stop();
    }

    #[test_id(tc3v8re)]
    #[test]
    fn the_broker_is_the_one_look_on_a_period_and_two_failed_connects_in_a_row_raise_broker_down() {
        let mut fx = Fixture::new(&[("SPIRA_HEIMDALL_BROKER_SECS", "1")]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        let lists = fx.count(&["condition", "list"]);
        fx.broker.stop();
        assert_eq!(program.settled().0, None);
        assert_eq!(
            fx.count(&["condition", "list"]),
            lists + 1,
            "one full look for the first failed connect"
        );
        fx.until(&["condition", "set"], 1);
        let set = fx
            .world
            .0
            .lock()
            .unwrap()
            .calls
            .iter()
            .find(|c| c[..2] == ["condition", "set"])
            .cloned()
            .unwrap();
        assert_eq!(set[2], "broker-down");
        fx.stop();
    }

    #[test_id(tv4a7ob)]
    #[test]
    fn a_broker_only_wake_that_finds_the_outage_as_it_was_makes_one_connect_and_nothing_else() {
        use std::sync::atomic::Ordering;
        let dir = testkit::TempDir::new("heimdall-broker-wake");
        let socket = dir.join("broker.sock");
        let connects = counting_broker(&socket);
        let fx = Fixture::new(&[
            ("SPIRA_HEIMDALL_BROKER_SECS", "1"),
            ("SPIRA_BROKER_SOCKET", socket.to_str().unwrap()),
        ]);
        let program = fx.serve();
        assert_eq!(program.started(), None);
        let (state, lists, gates, statuses, connected) = (
            fx.state(),
            fx.count(&["condition", "list"]),
            fx.count(&["section", "get"]),
            fx.count(&["scheduler", "status"]),
            connects.load(Ordering::SeqCst),
        );
        while connects.load(Ordering::SeqCst) < connected + 2 {
            std::thread::yield_now(); // waits-on: the program's broker connects; cap: the test's own runner timeout
        }
        fx.stop();
        assert_eq!(fx.state(), state);
        assert_eq!(fx.count(&["condition", "list"]), lists);
        assert_eq!(fx.count(&["section", "get"]), gates);
        assert_eq!(fx.count(&["scheduler", "status"]), statuses);
        program.silent();
    }
}
