//! A content read cut while `spira-lc serve` cannot reach its content store, against a real Dolt
//! server behind a port that refuses until opened, judged by the real slow-query check. Its own
//! binary: the check reads this process's config.

#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;

use spira_otel::fixture::{spans_in, Collector, Post};

/// The tool on this process's PATH, else on the harness's declared tool path (`spira.path`) or
/// the round VM's `~/spira-env/bin`. A tool found nowhere is `None`: the caller skips, as the
/// other real-tool integration tests do when their binary is absent.
fn tool(name: &str) -> Option<String> {
    let on = |dirs: &str| {
        dirs.split(':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(d).join(name))
            .find(|p| p.is_file())
    };
    let declared = spira_config::process::cfg("SPIRA_PATH").unwrap_or_default();
    let env_bin = std::env::var("HOME")
        .map(|h| format!("{h}/spira-env/bin"))
        .unwrap_or_default();
    let found = on(&std::env::var("PATH").unwrap_or_default())
        .or_else(|| on(&declared))
        .or_else(|| on(&env_bin));
    found.map(|p| p.display().to_string())
}

fn report(text: &str, key: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or_default()
        .to_string()
}

/// A private Dolt server holding the beads schema.
struct Store {
    dir: testkit::TempDir,
    fixture: String,
    db: String,
    port: String,
    dolt: String,
}

impl Store {
    fn up() -> Option<Store> {
        let dir = testkit::TempDir::new("lcu");
        let Some(dolt) = std::env::var("TESTDB_DOLT")
            .ok()
            .filter(|b| !b.is_empty())
            .or_else(|| tool("dolt"))
        else {
            eprintln!("SKIP: no dolt on PATH, spira.path or ~/spira-env/bin");
            return None;
        };
        let root = std::env::var("TESTDB_ROOT")
            .ok()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| dir.join("db").display().to_string());
        let out = Command::new(testkit::bin_exe("testenv"))
            .args([
                "testdb",
                "up",
                "--tag",
                "content-unreachable",
                "--dolt",
                &dolt,
            ])
            .arg("--schema")
            .arg(testkit::manifest_dir().join("beads-schema.sql"))
            .args(["--root", &root])
            .output()
            .expect("testenv runs");
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "testdb up: {text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(Store {
            dir,
            fixture: report(&text, "TESTDB_FIXTURE"),
            db: report(&text, "TESTDB_DIR"),
            port: report(&text, "TESTDB_SERVER_PORT"),
            dolt,
        })
    }

    fn create_bead(&self) -> &'static str {
        let out = Command::new(&self.dolt)
            .args(["--host", "127.0.0.1", "--port", &self.port, "--no-tls"])
            .args(["-u", "root", "-p", "", "--use-db", "sptest", "sql", "-q"])
            .arg("INSERT INTO issues (id, title, description, design, acceptance_criteria, notes) VALUES ('sp-seed0', 'a bead to list', '', '', '', '')")
            .output()
            .expect("dolt runs");
        assert!(out.status.success(), "{out:?}");
        "sp-seed0"
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = Command::new(testkit::bin_exe("testenv"))
            .args(["testdb", "down", "--fixture", &self.fixture])
            .output();
    }
}

/// A port in front of the store that refuses every connection until it is opened.
struct Gate {
    port: u16,
    store: String,
    /// How long each piece of the store's answers is held before it is passed on.
    slow_ms: Arc<AtomicU64>,
    open: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
}

impl Gate {
    fn shut(store: &Store) -> Gate {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Gate {
            port,
            store: format!("127.0.0.1:{}", store.port),
            slow_ms: Default::default(),
            open: None,
        }
    }

    fn open(&mut self) {
        let listener = TcpListener::bind(("127.0.0.1", self.port)).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (stopped, store, slow_ms) = (stop.clone(), self.store.clone(), self.slow_ms.clone());
        let accepting = std::thread::spawn(move || {
            for client in listener.incoming() {
                if stopped.load(SeqCst) {
                    return;
                }
                let (client, server) = (client.unwrap(), TcpStream::connect(&store).unwrap());
                let answers = (
                    server.try_clone().unwrap(),
                    client.try_clone().unwrap(),
                    slow_ms.clone(),
                );
                for (from, to, slow) in [(client, server, Default::default()), answers] {
                    std::thread::spawn(move || pass_on(from, to, &slow));
                }
            }
        });
        self.open = Some((stop, accepting));
    }

    fn close(&mut self) {
        let Some((stop, accepting)) = self.open.take() else {
            return;
        };
        stop.store(true, SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        accepting.join().unwrap();
    }
}

fn pass_on(mut from: TcpStream, mut to: TcpStream, slow_ms: &AtomicU64) {
    let mut piece = [0u8; 8192];
    while let Ok(n @ 1..) = from.read(&mut piece) {
        std::thread::sleep(Duration::from_millis(slow_ms.load(SeqCst))); // clock-safe: the slow server under test, not a wait for one
        if to.write_all(&piece[..n]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(std::net::Shutdown::Both);
}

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
    assert!(answer.out.contains(id), "{}", answer.out);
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
fn a_content_read_cut_on_a_store_that_answers_slowly_is_unmarked_and_still_alarms() {
    use spira_store::lc_call::DEADLINE_ANSWER;
    let Some(store) = Store::up() else { return };
    let mut gate = Gate::shut(&store);
    let (lc, _broker) = lc_behind(&store, &mut gate, true, &[]);
    let mut sends = 1;
    while sent_once(&lc).unwrap_or_else(|_| panic!("no reply")).code != 0 {
        sends += 1;
    }
    let before = cut_lines(&slow_log_after(&lc, sends)).len();
    gate.slow_ms.store(700, std::sync::atomic::Ordering::SeqCst);
    let got = sent_once(&lc).unwrap_or_else(|_| panic!("no reply"));
    assert_eq!(got.text(), DEADLINE_ANSWER);
    let log = slow_log_after(&lc, sends + 1);
    assert_eq!(cut_lines(&log).len(), before + 1, "{log}");
    assert!(!log.contains("content_store_unreachable"), "{log}");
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
