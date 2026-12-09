//! A content read cut while `spira-lc serve` cannot reach its content store, against a real Dolt
//! server behind a port that refuses until opened, judged by the real slow-query check. Its own
//! binary: the check reads this process's config.

#[macro_use]
extern crate spira_test_id;

mod shared;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;

use shared::{Gate, Store};
use spira_otel::fixture::{spans_in, Collector, Post};

struct Lc {
    toml: PathBuf,
    home: PathBuf,
    dir: PathBuf,
    collector: Collector,
    child: Option<Child>,
}

impl Lc {
    fn command(&self) -> Command {
        let mut c = Command::new(testkit::bin_exe("spira-lc"));
        c.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", &self.home)
            .env("SPIRA_RELEASE", self.dir.join("release"))
            .env("HOME", self.dir.join("home"));
        c
    }

    fn admin(&self, verb: &str) {
        let out = self.command().arg(verb).output().expect("spira-lc runs");
        assert!(out.status.success(), "{verb}: {out:?}");
    }

    fn serve(&mut self) {
        let mut child = self
            .command()
            .arg("serve")
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc serve runs");
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        self.child = Some(child);
        let (mut line, mut said) = (String::new(), String::new());
        while !line.contains(" ready after ") {
            line.clear();
            assert!(
                stderr.read_line(&mut line).unwrap() > 0,
                "the server stopped before it said ready: {said}"
            );
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    }
}

impl Drop for Lc {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn content_spans(posts: &[Post]) -> usize {
    spans_in(posts)
        .iter()
        .filter(|s| s.name == "content")
        .count()
}

/// Shorter than the 600 ms a refused connect is retried for, so each read of a shut store is cut.
const CUT_DEADLINE_MS: &str = "400";

/// A served `spira-lc` whose content store is `gate`, left open or shut as asked once the reader
/// is provisioned through it.
fn lc_behind(
    store: &Store,
    gate: &mut Gate,
    open: bool,
    extra: &[(&str, &str)],
) -> (Lc, testkit::broker::Broker) {
    let broker = testkit::broker::Broker::up();
    let dir = store.dir.join("lc");
    std::fs::create_dir_all(dir.join("run")).unwrap();
    std::fs::create_dir_all(dir.join("release/bin")).unwrap();
    let home = spira_config::resolve::locate_home_for_process()
        .expect("SPIRA_HOME names the harness tree");
    let guards = dir.join("statute-guards");
    std::fs::write(&guards, "").unwrap();
    let at = |name: &str| dir.join(name).display().to_string();
    let (d, run, control, socket) = (
        dir.display().to_string(),
        at("run"),
        at("control.db"),
        at("s"),
    );
    let (reader, writer, guards) = (
        at("reader.credential"),
        at("writer.credential"),
        guards.display().to_string(),
    );
    let runes = home.join("runes").display().to_string();
    let (port, bus) = (gate.port.to_string(), broker.socket().display().to_string());
    let collector = Collector::start();
    let mut declared: Vec<(&str, &str)> = vec![
        ("SPIRA_WORKSPACES", &d),
        ("SPIRA_RUN", &run),
        ("SPIRA_LC_STORE_PATH", &control),
        ("SPIRA_LC_SOCKET", &socket),
        ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
        ("SPIRA_DB", &store.db),
        ("SPIRA_BEADS_SQL_HOST", "127.0.0.1"),
        ("SPIRA_BEADS_SQL_PORT", &port),
        ("SPIRA_BEADS_SQL_USER", "spira_lc_ro"),
        ("SPIRA_BEADS_SQL_PASSWORD_FILE", &reader),
        ("SPIRA_BEADS_SQL_WRITER_PASSWORD_FILE", &writer),
        ("SPIRA_RUNES_DIR", &runes),
        ("SPIRA_STATUTE_GUARDS", &guards),
        ("SPIRA_BROKER_SOCKET", &bus),
        ("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr()),
        ("SPIRA_LC_REQUEST_DEADLINE_MS", CUT_DEADLINE_MS),
    ];
    declared.extend_from_slice(extra);
    let toml = spira_config::process::fixture_toml(&dir, &declared);
    let mut lc = Lc {
        toml,
        home,
        dir,
        collector,
        child: None,
    };
    gate.open();
    lc.admin("admin-create-store");
    lc.admin("admin-provision-reader");
    if !open {
        gate.close();
    }
    lc.serve();
    (lc, broker)
}

const CONTENT_LIST: [&str; 3] = ["content", "list", "--json"];

fn sent_once(lc: &Lc) -> Result<spira_store::lc_call::Reply, spira_store::lc_call::Fail> {
    let argv = CONTENT_LIST.map(String::from);
    spira_store::lc_call::connect_within(&lc.dir.join("s"), Duration::from_secs(30))
        .and_then(|stream| spira_store::lc_call::exchange_once(stream, &argv, None))
}

/// The slow log once the server has written the span of each of `requests` content calls, which
/// it does after their lines.
fn slow_log_after(lc: &Lc, requests: usize) -> String {
    assert!(
        lc.collector
            .wait_until(|p| content_spans(p) >= requests, Duration::from_secs(30)),
        "no span for each of {requests} content calls"
    );
    std::fs::read_to_string(lc.dir.join("run/slow-queries.log")).unwrap_or_default()
}

fn cut_lines(log: &str) -> Vec<&str> {
    log.lines()
        .filter(|l| l.contains("\tcontent:list") && l.contains("\tREQUEST-CUT"))
        .collect()
}

/// One pass of the slow-query check over `lc`'s log, through the real intake: what it noted.
fn slow_query_check(lc: &Lc, metrics: &str) -> String {
    let release = lc.dir.join("release");
    let _env = testkit::env(&[
        ("SPIRA_TOML", Some(lc.toml.to_str().unwrap())),
        ("SPIRA_HOME", Some(lc.home.to_str().unwrap())),
        ("SPIRA_RELEASE", Some(release.to_str().unwrap())),
        ("SPIRA_DB", None),
    ]);
    let run = lc.dir.join("run");
    let later = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 120;
    let ran = spira_config::process::with_fresh(|| {
        watchtower::slow_query::run(
            later,
            &run,
            &run.join("slow-queries.log"),
            "",
            "spira",
            1000,
            metrics,
        )
    });
    ran.expect("the fixture's config resolves");
    std::fs::read_to_string(run.join("incident-alarms.tsv")).unwrap_or_default()
}

#[test_id(t8kz5pn)]
#[test]
fn a_content_read_cut_while_the_store_refuses_is_answered_by_the_retry_and_raises_nothing() {
    use spira_store::lc_call::{retrying_under, RetryPolicy, DEADLINE, DEADLINE_ANSWER};
    let Some(store) = Store::up() else { return };
    let id = store.create_bead();
    let mut gate = Gate::shut(&store);
    let (lc, _broker) = lc_behind(&store, &mut gate, false, &[]);
    let (mut sends, mut cuts) = (0, 0);
    let argv = CONTENT_LIST.map(String::from);
    let policy = RetryPolicy {
        backoff: Duration::from_millis(10),
        backoff_max: Duration::from_millis(20),
        budget: Duration::from_secs(60),
    };
    let answer = retrying_under(
        &argv,
        &lc.dir.join("s"),
        DEADLINE,
        Duration::MAX,
        || Ok(policy),
        |_| {
            let got = sent_once(&lc);
            sends += 1;
            if got.as_ref().is_ok_and(|r| r.text() == DEADLINE_ANSWER) {
                cuts += 1;
                if cuts == 1 {
                    gate.open();
                }
            }
            got
        },
    )
    .unwrap_or_else(|_| panic!("the retry was not answered"));
    assert_eq!(answer.code, 0, "{}{}", answer.out, answer.err);
    assert!(answer.out.contains(&id), "{}", answer.out);
    assert!(cuts >= 1, "no attempt was cut");
    let log = slow_log_after(&lc, sends);
    let cut = cut_lines(&log);
    assert_eq!(cut.len(), cuts, "{log}");
    assert!(
        cut.iter()
            .all(|l| l.ends_with("\tcontent_store_unreachable=1")),
        "{log}"
    );
    assert_eq!(slow_query_check(&lc, ""), "", "{log}");
}

#[test_id(t7t94v6)]
#[test]
fn a_slow_read_once_an_unreachable_store_has_answered_again_is_unmarked_and_alarms() {
    use spira_store::lc_call::DEADLINE_ANSWER;
    let Some(store) = Store::up() else { return };
    let mut gate = Gate::shut(&store);
    let (lc, _broker) = lc_behind(&store, &mut gate, false, &[]);
    let refused = sent_once(&lc).unwrap_or_else(|_| panic!("no reply"));
    assert_eq!(refused.text(), DEADLINE_ANSWER);
    gate.open();
    let mut sends = 2;
    while sent_once(&lc).unwrap_or_else(|_| panic!("no reply")).code != 0 {
        sends += 1;
    }
    let before = cut_lines(&slow_log_after(&lc, sends)).len();
    gate.slow_ms.store(700, SeqCst);
    let got = sent_once(&lc).unwrap_or_else(|_| panic!("no reply"));
    assert_eq!(got.text(), DEADLINE_ANSWER);
    let log = slow_log_after(&lc, sends + 1);
    assert_eq!(cut_lines(&log).len(), before + 1, "{log}");
    let last = cut_lines(&log).pop().unwrap_or_default();
    assert!(!last.contains("content_store_unreachable"), "{log}");
    let noted = slow_query_check(&lc, "");
    assert!(noted.contains("DEADLINE CUT: content:list"), "{noted}");
}

#[test_id(tzwwql1)]
#[test]
fn a_caller_whose_budget_runs_out_while_the_store_is_unreachable_still_alarms_by_name() {
    let Some(store) = Store::up() else { return };
    let mut gate = Gate::shut(&store);
    let metrics = spira_otel::fixture::FakeStore::start();
    let (lc, _broker) = lc_behind(
        &store,
        &mut gate,
        false,
        &[
            ("SPIRA_METRICS_ENDPOINT", metrics.addr()),
            ("SPIRA_LC_RETRY_BUDGET_MS", "1500"),
            ("SPIRA_LC_RETRY_BACKOFF_MS", "10"),
            ("SPIRA_LC_RETRY_BACKOFF_MAX_MS", "20"),
        ],
    );
    let out = lc
        .command()
        .args(CONTENT_LIST)
        .env("SPIRA_CALLER", "fixture-caller")
        .output()
        .expect("spira-lc runs");
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let log = slow_log_after(&lc, 1);
    let cut = cut_lines(&log);
    assert!(
        !cut.is_empty()
            && cut
                .iter()
                .all(|l| l.ends_with("\tcontent_store_unreachable=1")),
        "{log}"
    );
    let noted = slow_query_check(&lc, metrics.addr());
    assert!(
        noted.contains("RETRY BUDGET SPENT: content list by fixture-caller after "),
        "{noted}\n{log}"
    );
}

#[test_id(tnclfqx)]
#[test]
fn a_read_sent_as_soon_as_the_server_says_ready_is_not_marked_restart() {
    let _env = testkit::env_read();
    use spira_store::lc_call::{DEADLINE_ANSWER, RESTART_MARK};
    let Some(store) = Store::up() else { return };
    let mut gate = Gate::shut(&store);
    // Accepts and never answers, so the start-up metrics push holds its full deadline.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let metrics = silent.local_addr().unwrap().to_string();
    let (lc, _broker) = lc_behind(
        &store,
        &mut gate,
        false,
        &[("SPIRA_METRICS_ENDPOINT", &metrics)],
    );
    let got = sent_once(&lc).unwrap_or_else(|_| panic!("no reply"));
    assert_eq!(got.text(), DEADLINE_ANSWER);
    let log = slow_log_after(&lc, 1);
    let cut = cut_lines(&log);
    assert_eq!(cut.len(), 1, "{log}");
    assert!(!cut[0].contains(RESTART_MARK), "{log}");
    drop(silent);
}
