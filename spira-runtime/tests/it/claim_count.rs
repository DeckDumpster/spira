//! `claim-count` through the scheduler's own call path: the engine fetches the live list from a
//! served `spira-lc` store, hands it to the decider and runs what comes back.

use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use runtime_host::facts::StoreFacts;
use runtime_watchers::claim_count::{self, ClaimCount};
use testkit::TempDir;

struct Store {
    dir: TempDir,
    socket: PathBuf,
    toml: PathBuf,
    child: Option<Child>,
}

fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    match (var("SPIRA_HOME"), var("SPIRA_RELEASE")) {
        (Some(h), _) => PathBuf::from(h),
        (None, Some(r)) => PathBuf::from(r).join("spira"),
        _ => panic!("neither SPIRA_HOME nor SPIRA_RELEASE is set: run under `work test`"),
    }
}

impl Store {
    fn serving() -> Store {
        let dir = TempDir::new("claim-count-it");
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::create_dir_all(dir.join("release/bin")).unwrap();
        let socket = dir.join("lc.sock");
        let declared = [
            ("SPIRA_WORKSPACES", dir.display().to_string()),
            ("SPIRA_RUN", run.display().to_string()),
            (
                "SPIRA_LC_STORE_PATH",
                dir.join("control.db").display().to_string(),
            ),
            ("SPIRA_LC_SOCKET", socket.display().to_string()),
        ];
        let declared: Vec<(&str, &str)> = declared.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let toml = testkit::config_fixture::fixture(&home(), &dir, &declared);
        let mut store = Store {
            dir,
            socket,
            toml,
            child: None,
        };
        let created = store.lc(&["admin-create-store"]);
        assert!(created.status.success(), "{}", text(&created.stderr));
        let mut child = store
            .command(&["serve"])
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc serve runs");
        let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
        let (mut said, mut line) = (String::new(), String::new());
        while !line.contains(" ready after ") {
            line.clear();
            assert!(
                stderr.read_line(&mut line).expect("serve's stderr reads") > 0,
                "serve ended before it was ready: {said}"
            );
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        store.child = Some(child);
        store
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(testkit::bin_exe("spira-lc"));
        cmd.args(args)
            .env_clear()
            .env("PATH", self.dir.join("release/bin"))
            .env("HOME", self.dir.join("home"))
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", home())
            .env("SPIRA_RELEASE", self.dir.join("release"));
        cmd
    }

    fn lc(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("spira-lc runs")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.lc(args);
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    }

    /// A live item that has been claimed by a builder `claims` times and released each time.
    fn claimed(&self, id: &str, claims: u32) {
        self.ok(&["create-bead", id, "--repo", "spira", "--ready"]);
        let claim =
            r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
        for n in 0..claims {
            let at = (2 * n).to_string();
            let next = (2 * n + 1).to_string();
            let event = |expect: &str, version: &str, kind: &str| {
                self.ok(&[
                    "event",
                    "bead",
                    id,
                    "--expect",
                    expect,
                    "--version",
                    version,
                    "--actor",
                    "t",
                    "--kind",
                    kind,
                ]);
            };
            event("READY", &at, claim);
            event("WORKING", &next, r#""Release""#);
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test_id(tp7d2xk)]
#[test]
fn a_turn_publishes_the_item_at_the_threshold_and_the_store_records_the_schedulers_read_as_claim_counts(
) {
    let store = Store::serving();
    store.claimed("sp-first", 4);
    store.claimed("sp-second", 3);
    let row = ClaimCount {
        interval_ms: 90_000,
        every: 4,
    };
    let mut rig = TaskRig::new(1, claim_count::registration(row))
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: store.socket.clone(),
            bound: runtime_host::facts::FETCH_BOUND,
        }))
        .double(runtime_watchers::WATCH_PUBLISH, |_| Ok(String::new()));
    rig.tick(claim_count::STREAM, EventKind::new(claim_count::TICK, ""))
        .expect("the tick runs");
    let published: Vec<serde_json::Value> = rig
        .requested()
        .iter()
        .filter(|q| q.name == runtime_watchers::WATCH_PUBLISH)
        .map(|q| serde_json::from_str(&q.input).expect("a publish input is json"))
        .collect();
    assert_eq!(published.len(), 1, "{published:?}");
    let set: Vec<&str> = published[0]["set"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        (published[0]["prefix"].as_str(), set),
        (Some("watch/claim-count"), vec!["sp-first"]),
        "{published:?}"
    );
    let read: serde_json::Value =
        serde_json::from_str(&store.ok(&["task-reads"])).expect("task-reads is json");
    let prefixes: Vec<&str> = read["claim-count"]
        .as_array()
        .unwrap_or_else(|| panic!("no read recorded under claim-count: {read}"))
        .iter()
        .filter_map(|p| p.as_str())
        .collect();
    assert!(prefixes.contains(&"lifecycle/"), "{read}");
}
