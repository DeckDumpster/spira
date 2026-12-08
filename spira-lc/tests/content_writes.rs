//! The bd writes the SQL writer serves, made through every verb that asks for one, against a
//! real Dolt server: with a provisioned writer each is one transaction and starts no process;
//! without one it is refused by the key that provisions the writer.

#[macro_use]
extern crate spira_test_id;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use opentelemetry_proto::tonic::common::v1::any_value::Value;
use spira_otel::fixture::{spans_in, Collector, Post};

/// The re-sends of one request before it is reported as never answered.
const MOST_SENDS: usize = 5000;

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

fn fresh_request_id() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "content-writes-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn report(text: &str, key: &str) -> String {
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or_default()
        .to_string()
}

struct Store {
    dir: testkit::TempDir,
    fixture: String,
    db: String,
    port: String,
    seeded: std::sync::atomic::AtomicU64,
}

impl Store {
    fn up() -> Option<Store> {
        Store::loading(&testkit::manifest_dir().join("beads-schema.sql"))
    }

    /// A private server holding no beads store: only the one empty database testdb makes.
    fn empty() -> Option<Store> {
        let dir = testkit::TempDir::new("lcw-empty");
        let schema = dir.join("empty.sql");
        std::fs::write(&schema, "SELECT 1;\n").unwrap();
        Store::loading(&schema)
    }

    fn loading(schema: &Path) -> Option<Store> {
        let dir = testkit::TempDir::new("lcw");
        let Some(dolt) = std::env::var("TESTDB_DOLT")
            .ok()
            .filter(|b| !b.is_empty())
            .or_else(|| tool("dolt"))
        else {
            eprintln!("SKIP: no dolt on PATH, spira.path or ~/spira-env/bin");
            return None;
        };
        let mut up = Command::new(testkit::bin_exe("testenv"));
        up.args(["testdb", "up", "--tag", "content-writes", "--dolt", &dolt])
            .arg("--schema")
            .arg(schema);
        let root = std::env::var("TESTDB_ROOT")
            .ok()
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| dir.join("db").display().to_string());
        up.args(["--root", &root]);
        let out = up.output().expect("testenv runs");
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
            seeded: Default::default(),
        })
    }

    /// A statement on the fixture's server as its root user: how a test plants state the writer
    /// never writes, such as a stale `is_blocked` flag, and settles it into a Dolt commit.
    /// `run_committer` commits this branch concurrently, so a test-side commit passes `--allow-empty`.
    fn sql(&self, statement: &str) {
        self.sql_said(statement);
    }

    fn sql_said(&self, statement: &str) -> String {
        self.dolt_sql(statement, &[])
    }

    fn dolt_sql(&self, statement: &str, format: &[&str]) -> String {
        let dolt = std::env::var("TESTDB_DOLT")
            .ok()
            .filter(|b| !b.is_empty())
            .or_else(|| tool("dolt"))
            .expect("dolt, as the store came up with it");
        let out = Command::new(dolt)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &self.port,
                "--no-tls",
                "-u",
                "root",
                "-p",
                "",
                "--use-db",
                "sptest",
                "sql",
            ])
            .args(format)
            .args(["-q", statement])
            .output()
            .expect("dolt runs");
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{statement}: {said}");
        said
    }

    /// Whether the store holds `id` as blocked: its flag, as every ready query reads it.
    fn is_blocked(&self, id: &str) -> bool {
        let said = self.dolt_sql(
            &format!("SELECT is_blocked FROM issues WHERE id = '{id}'"),
            &["-r", "csv"],
        );
        match said.lines().nth(1).map(str::trim) {
            Some("1") => true,
            Some("0") => false,
            _ => panic!("no flag for {id}: {said}"),
        }
    }

    /// A bead the writes land on, planted as a row: the writer under test is never its author.
    fn create_bead(&self) -> String {
        self.create_bead_under("sp")
    }

    fn create_bead_under(&self, prefix: &str) -> String {
        let id = format!(
            "{prefix}-seed{}",
            self.seeded
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.sql(&format!("INSERT INTO issues (id, title, description, design, acceptance_criteria, notes) VALUES ('{id}', 'a bead the writes land on', '', '', '', '')"));
        id
    }

    /// A gate bead holding `blocked`, planted as the rows a gate leaves.
    fn gate(&self, blocked: &str, await_type: &str, await_id: &str, timeout_ns: u64) -> String {
        let id = format!(
            "sp-gate{}",
            self.seeded
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        self.sql(&format!(
            "INSERT INTO issues (id, title, description, design, acceptance_criteria, notes, issue_type, await_type, await_id, timeout_ns, created_at) VALUES ('{id}', 'a gate', '', '', '', '', 'gate', '{await_type}', '{await_id}', {timeout_ns}, UTC_TIMESTAMP()); \
             INSERT INTO dependencies (id, issue_id, type, created_by, depends_on_issue_id) VALUES (UUID(), '{blocked}', 'blocks', 'test', '{id}'); \
             UPDATE issues SET is_blocked = 1 WHERE id = '{blocked}'"
        ));
        id
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = Command::new(testkit::bin_exe("testenv"))
            .args(["testdb", "down", "--fixture", &self.fixture])
            .output();
    }
}

/// A guard step gets a quarter of the request deadline; at the shipped one a cold policy load
/// on a loaded host overruns it and answers "cannot tell: policy". This is the ceiling the key
/// admits; a test of the cut pins its own.
const UNHURRIED_REQUEST_DEADLINE_MS: &str = "3000";

struct Lc {
    toml: PathBuf,
    home: PathBuf,
    dir: PathBuf,
    collector: Collector,
    bd_log: PathBuf,
    bd: String,
    child: Option<Child>,
    runner: Option<Child>,
    /// Whether the last settled request was answered the deadline first: the span of a request
    /// cut at its deadline is written before its worker's children are counted.
    cut: std::sync::atomic::AtomicBool,
}

impl Lc {
    fn new(store: &Store, name: &str, writer_file: &str) -> Lc {
        Lc::with_keys(store, name, writer_file, &[])
    }

    /// [`Lc::new`] with `keys` laid over the fixture's config.
    fn with_keys(store: &Store, name: &str, writer_file: &str, keys: &[(&str, &str)]) -> Lc {
        let dir = store.dir.join(name);
        let run = dir.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::create_dir_all(dir.join("release/bin")).unwrap();
        let bd_log = dir.join("bd-argv.log");
        let bd_program = recording_bd(&dir, &bd_log);
        let reader = dir.join("reader.credential");
        let harness = spira_config::resolve::locate_home_for_process()
            .expect("SPIRA_HOME names the harness tree");
        let guards = dir.join("statute-guards");
        std::fs::write(
            &guards,
            "law-fixture-forbids-the-phrase | refuse | forbidden phrase\n",
        )
        .unwrap();
        let (runes, guards) = (
            harness.join("runes").display().to_string(),
            guards.display().to_string(),
        );
        let (d, r, ctl, sock) = (
            dir.display().to_string(),
            run.display().to_string(),
            dir.join("control.db").display().to_string(),
            dir.join("s").display().to_string(),
        );
        let (rf, db) = (reader.display().to_string(), store.db.clone());
        let (mail, index, kinds) = (
            dir.join("mail").display().to_string(),
            dir.join("mail/index").display().to_string(),
            harness.join("mail/kinds").display().to_string(),
        );
        let mut declared: Vec<(&str, &str)> = vec![
            ("SPIRA_WORKSPACES", &d),
            ("SPIRA_RUN", &r),
            ("SPIRA_LC_STORE_PATH", &ctl),
            ("SPIRA_LC_SOCKET", &sock),
            ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9"),
            ("SPIRA_DB", &db),
            ("SPIRA_BEADS_SQL_HOST", "127.0.0.1"),
            ("SPIRA_BEADS_SQL_PORT", &store.port),
            ("SPIRA_BEADS_SQL_USER", "spira_lc_ro"),
            ("SPIRA_BEADS_SQL_PASSWORD_FILE", &rf),
            ("SPIRA_BEADS_SQL_WRITER_PASSWORD_FILE", writer_file),
            ("SPIRA_RUNES_DIR", &runes),
            ("SPIRA_STATUTE_GUARDS", &guards),
            ("SPIRA_MAIL", &mail),
            ("SPIRA_MAIL_INDEX", &index),
            ("SPIRA_MAIL_KINDS", &kinds),
        ];
        declared.push((
            "SPIRA_LC_REQUEST_DEADLINE_MS",
            UNHURRIED_REQUEST_DEADLINE_MS,
        ));
        declared.extend_from_slice(keys);
        let collector = Collector::start();
        declared.push(("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr()));
        let toml = spira_config::process::fixture_toml(&dir, &declared);
        let home = spira_config::resolve::locate_home_for_process()
            .expect("SPIRA_HOME names the harness tree");
        Lc {
            toml,
            home,
            dir,
            collector,
            bd_log,
            bd: bd_program,
            child: None,
            runner: None,
            cut: Default::default(),
        }
    }

    fn command(&self) -> Command {
        let mut c = Command::new(testkit::bin_exe("spira-lc"));
        c.env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.dir.join("bdpath").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", &self.home)
            .env("SPIRA_RELEASE", self.dir.join("release"))
            .env("HOME", self.dir.join("home"))
            .env("SPIRA_MAIL_SH", testkit::bin_exe("mail"));
        c
    }

    /// One send of the request under `id`, as the `work` client sends it.
    fn send(&self, id: &str, args: &[&str], stdin: Option<&str>) -> (i32, String) {
        let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let stream =
            spira_store::lc_call::connect_within(&self.dir.join("s"), Duration::from_secs(30))
                .expect("the service answers");
        let reply = spira_store::lc_call::as_request(id, || {
            spira_store::lc_call::exchange_once(stream, &argv, stdin)
        })
        .unwrap_or_else(|_| panic!("no answer to {args:?}"));
        (reply.code, format!("{}{}", reply.out, reply.err))
    }

    /// The request under a fresh id, sent once.
    fn run(&self, args: &[&str], stdin: Option<&str>) -> (i32, String) {
        self.send(&fresh_request_id(), args, stdin)
    }

    /// The request's own answer: while the reply is the deadline, the same request is sent again,
    /// and the service's ledger holds each send until the first send's worker records its answer.
    fn settled(&self, args: &[&str], stdin: Option<&str>) -> (i32, String) {
        let id = fresh_request_id();
        self.cut.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut last = String::new();
        for _ in 0..MOST_SENDS {
            let (rc, out) = self.send(&id, args, stdin);
            if !out.contains("deadline") {
                return (rc, out);
            }
            self.cut.store(true, std::sync::atomic::Ordering::Relaxed);
            last = out;
        }
        panic!("{args:?} not answered in {MOST_SENDS} sends: last reply {last}")
    }

    /// The record's own answer to a verb the service recorded for the runner; any other answer as it stands.
    fn finished(&self, rc: i32, out: String) -> (i32, String) {
        match spira_store::lc_call::queued_id(&out).filter(|_| rc == 0) {
            Some(recorded) => {
                let done = spira_store::lc_call::LcClient::socket(self.dir.join("s"))
                    .await_record(recorded)
                    .unwrap_or_else(|_| panic!("no record of {recorded}"));
                (done.code, format!("{}{}", done.out, done.err))
            }
            None => (rc, out),
        }
    }

    fn admin(&self, verb: &str) {
        let out = self.command().arg(verb).output().expect("spira-lc runs");
        assert!(
            out.status.success(),
            "{verb}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn serve(&mut self) {
        self.serve_said();
    }

    /// Starts the service and returns what it wrote to stderr before it said ready.
    fn serve_said(&mut self) -> String {
        let (said, mut stderr) = self.serve_listening();
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
        said
    }

    /// [`Lc::serve_said`], handing back the rest of stderr for the caller to read.
    fn serve_listening(&mut self) -> (String, BufReader<std::process::ChildStderr>) {
        let mut child = self
            .command()
            .arg("serve")
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc serve runs");
        let mut stderr = BufReader::new(child.stderr.take().unwrap());
        let (mut line, mut said) = (String::new(), String::new());
        while !line.contains(" ready after ") {
            line.clear();
            assert!(
                stderr.read_line(&mut line).unwrap() > 0,
                "the server stopped before it said ready: {said}"
            );
            said.push_str(&line);
        }
        self.child = Some(child);
        // the scheduler's stand-in: the service records a `work` request and a runner runs it
        self.runner = Some(
            self.command()
                .arg("work-run")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spira-lc work-run runs"),
        );
        (said, stderr)
    }

    /// The children counted by every span of `method` among `posts`.
    fn children_in(posts: &[Post], method: &str) -> Vec<i64> {
        spans_in(posts)
            .iter()
            .filter(|span| span.name == method)
            .map(|span| {
                match span
                    .attributes
                    .iter()
                    .find(|a| a.key == "spira.children")
                    .and_then(|a| a.value.clone())
                    .and_then(|v| v.value)
                {
                    Some(Value::IntValue(n)) => n,
                    _ => 0,
                }
            })
            .collect()
    }

    fn spans(&self, method: &str) -> Vec<i64> {
        Self::children_in(&self.collector.posts(), method)
    }

    /// The most children among the spans of `method` past the first `before`, once there is one.
    fn next_children(&self, method: &str, before: usize, args: &[&str]) -> i64 {
        assert!(
            self.collector.wait_until(
                |p| Self::children_in(p, method).len() > before,
                Duration::from_secs(30)
            ),
            "no {method} span after {args:?}"
        );
        self.spans(method)[before..]
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
    }

    /// The `spira.children` of the span the request `args` makes.
    fn children_of(&self, method: &str, args: &[&str], stdin: Option<&str>) -> (String, i64) {
        let before = self.spans(method).len();
        let (rc, said) = self.settled(args, stdin);
        let children = self.next_children(method, before, args);
        let (rc, out) = self.finished(rc, said);
        assert!(rc == 0, "{args:?}: {out}");
        (out, children)
    }

    /// A request the service refuses: its exit code, its answer, and the children its span counted.
    fn refused_of(&self, method: &str, args: &[&str], stdin: Option<&str>) -> (i32, String, i64) {
        let before = self.spans(method).len();
        let (rc, out) = self.settled(args, stdin);
        (rc, out, self.next_children(method, before, args))
    }

    /// The bead as `content show --json` prints it, once its own span is written, so a later
    /// request never mistakes it for its own.
    fn shows(&self, id: &str) -> String {
        self.children_of("content", &["content", "show", id, "--json"], None)
            .0
    }
}

impl Drop for Lc {
    fn drop(&mut self) {
        if let Some(c) = self.runner.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

struct Verb {
    name: &'static str,
    args: Vec<String>,
    stdin: Option<&'static str>,
    method: &'static str,
    seen: &'static str,
}

fn verbs(id: &str) -> Vec<Verb> {
    let v = |a: &[&str]| a.iter().map(|s| s.replace("ID", id)).collect::<Vec<_>>();
    vec![
        Verb {
            name: "work note -",
            args: v(&["work", "ID", "note", "-", "--actor", "builder"]),
            stdin: Some("a note from work note"),
            method: "work",
            seen: "a note from work note",
        },
        Verb {
            name: "content note (other bead)",
            args: v(&["content", "note", "ID", "a note from note-on"]),
            stdin: None,
            method: "content",
            seen: "a note from note-on",
        },
        Verb {
            name: "content label add",
            args: v(&["content", "label", "add", "ID", "writes:added"]),
            stdin: None,
            method: "content",
            seen: "writes:added",
        },
        Verb {
            name: "bd-note",
            args: v(&["bd-note", "ID", "a note from bd-note"]),
            stdin: None,
            method: "bd-note",
            seen: "a note from bd-note",
        },
        Verb {
            name: "content note",
            args: v(&["content", "note", "ID", "a note from content note"]),
            stdin: None,
            method: "content",
            seen: "a note from content note",
        },
        Verb {
            name: "content label remove",
            args: v(&["content", "label", "remove", "ID", "writes:added"]),
            stdin: None,
            method: "content",
            seen: "",
        },
    ]
}

fn drive(lc: &Lc, id: &str) -> Vec<(&'static str, i64, bool)> {
    let mut children = vec![];
    for verb in verbs(id) {
        let args: Vec<&str> = verb.args.iter().map(String::as_str).collect();
        if verb.name == "content label remove" {
            assert!(
                lc.shows(id).contains("writes:added"),
                "label-add did not land before label-remove"
            );
        }
        children.push((
            verb.name,
            lc.children_of(verb.method, &args, verb.stdin).1,
            lc.cut.load(std::sync::atomic::Ordering::Relaxed),
        ));
        let shown = lc.shows(id);
        if verb.name == "content label remove" {
            assert!(
                !shown.contains("writes:added"),
                "label-remove settled but the label is on {id}: {shown}"
            );
        } else {
            assert!(
                shown.contains(verb.seen),
                "{}: settled but {:?} is not on {id}: {shown}",
                verb.name,
                verb.seen
            );
            assert_eq!(
                shown.matches(verb.seen).count(),
                1,
                "{}: {:?} is not on the bead exactly once: {shown}",
                verb.name,
                verb.seen
            );
        }
    }
    children
}

fn provision(lc: &Lc) {
    lc.admin("admin-create-store");
    lc.admin("admin-provision-reader");
}

#[test_id(t6zrd6z)]
#[test]
fn with_a_provisioned_writer_every_note_and_label_verb_writes_in_sql_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let id = store.create_bead();
    let writer = store.dir.join("writer.credential");
    let mut lc = Lc::new(&store, "p", &writer.display().to_string());
    provision(&lc);
    lc.admin("admin-provision-writer");
    lc.serve();
    for (verb, children, _) in drive(&lc, &id) {
        assert_eq!(children, 0, "{verb} started a process");
    }
}

#[test_id(t3ulvxl)]
#[test]
fn a_content_write_is_answered_while_the_metrics_sink_still_stalls_its_push() {
    let Some(store) = Store::up() else { return };
    let id = store.create_bead();
    let writer = store.dir.join("writer.credential");
    let sink = Collector::hanging();
    let mut lc = Lc::with_keys(
        &store,
        "stall",
        &writer.display().to_string(),
        &[("SPIRA_METRICS_ENDPOINT", sink.addr())],
    );
    provision(&lc);
    lc.admin("admin-provision-writer");
    lc.serve();
    let (rc, out) = lc.settled(
        &["content", "note", &id, "written past a stalled sink"],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    let store_call = |posts: &[Post]| {
        posts
            .iter()
            .position(|p| p.body.windows(22).any(|w| w == b"spira_bead_store_calls"))
    };
    assert!(
        sink.wait_until(|posts| store_call(posts).is_some(), Duration::from_secs(30)),
        "the write pushes its store call"
    );
    let push = store_call(&sink.posts()).unwrap();
    assert!(
        sink.sender_waits(push),
        "the answer waited for the sink: the pusher had given up on its push before it arrived"
    );
}

#[test_id(tp4mu6r)]
#[test]
fn a_content_write_against_a_store_with_no_writer_key_is_refused_by_the_key_and_starts_no_bd() {
    let Some(store) = Store::up() else { return };
    let id = store.create_bead();
    let mut lc = Lc::new(&store, "u", "");
    provision(&lc);
    lc.serve();
    for args in [
        vec!["content", "note", id.as_str(), "refused note"],
        vec!["content", "label", "add", id.as_str(), "writes:refused"],
    ] {
        let (rc, out, children) = lc.refused_of("content", &args, None);
        assert_eq!(rc, 2, "{args:?} was not answered as a store fault: {out}");
        assert!(
            out.contains("spira.beads_sql_writer_password_file"),
            "{args:?} did not name the key: {out}"
        );
        assert_eq!(children, 0, "{args:?} started a process");
    }
    assert!(!lc.bd_log.exists(), "bd was started for a refused write");
    let shown = lc.shows(&id);
    assert!(
        !shown.contains("refused note") && !shown.contains("writes:refused"),
        "a refused write landed: {shown}"
    );
}

#[test_id(tmkbrgm)]
#[test]
fn work_open_items_answers_titles_and_outcomes_from_the_content_store_and_logs_under_its_own_name()
{
    let Some(store) = Store::up() else { return };
    let id = "sp-waiting1";
    store.sql(&format!(
        "INSERT INTO issues (id, title, description, design, acceptance_criteria, notes, priority) VALUES ('{id}', 'a waiting item', '## Outcome\nit answers\n\n## Build\nnot this', '', '', '', 1)"
    ));
    let mut lc = Lc::with_keys(&store, "oi", "", &[("SPIRA_SLOW_QUERY_MS", "0")]);
    provision(&lc);
    lc.serve();
    let (rc, out) = lc.settled(&["create-bead", id, "--repo", "spira", "--ready"], None);
    assert_eq!(rc, 0, "{out}");
    let (rc, out) = lc.settled(
        &[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--json",
            "--actor",
            "skuld",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    let rows: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(
        rows,
        serde_json::json!([{ "id": id, "state": "READY", "priority": 1, "title": "a waiting item", "outcome": "it answers" }])
    );
    let log = lc.dir.join("run/slow-queries.log");
    let mut polls = 0;
    while !std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .any(|l| {
            l.split('\t').nth(1) == Some("work:open-items")
                && l.split('\t').nth(4) == Some("REQUEST")
        })
    {
        polls += 1;
        assert!(
            polls < 3_000,
            "no work:open-items request line in {}",
            log.display()
        );
        std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the slow log, the signal waited on
    }
}

fn writer_lc(store: &Store, name: &str) -> Lc {
    writer_lc_with(store, name, &[])
}

fn writer_lc_with(store: &Store, name: &str, keys: &[(&str, &str)]) -> Lc {
    let writer = store.dir.join(format!("{name}.writer"));
    let mut lc = Lc::with_keys(store, name, &writer.display().to_string(), keys);
    provision(&lc);
    lc.admin("admin-provision-writer");
    lc.serve();
    lc
}

fn first_line(out: &str) -> String {
    out.lines().next().unwrap_or_default().trim().to_string()
}

#[test_id(tehblp4)]
#[test]
fn a_create_gets_its_id_from_the_server_in_the_one_transaction_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let seed = store.create_bead();
    let prefix = seed.split('-').next().unwrap().to_string();
    let lc = writer_lc(&store, "c");
    let (out, children) = lc.children_of(
        "content",
        &[
            "content",
            "create",
            "T",
            "--type",
            "task",
            "--labels",
            "repo:spira",
            "--silent",
            "--body-file",
            "-",
        ],
        Some("what the bead says\n"),
    );
    let id = first_line(&out);
    assert_eq!(
        spira_config::cite::citations(&id, &prefix),
        std::slice::from_ref(&id),
        "{out}"
    );
    assert_eq!(children, 0, "the create started a process: {out}");
    let shown = lc.shows(&id);
    assert!(
        shown.contains("what the bead says") && shown.contains("repo:spira"),
        "{shown}"
    );
    assert_ne!(
        lc.run(&["show", &seed], None).0,
        0,
        "a bead made outside the door has no lifecycle row"
    );
    let (rc, row) = lc.run(&["show", &id], None);
    assert!(
        rc == 0 && row.to_lowercase().contains("ready"),
        "create-bead files the lifecycle row from the create's output ({rc}): {row}"
    );
}

#[test_id(tw7d0m8)]
#[test]
fn a_create_the_store_can_allocate_no_id_for_is_cannot_tell() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "i");
    store.sql("DELETE FROM sptest.config WHERE `key` = 'issue_prefix'");
    let (rc, out) = lc.run(
        &[
            "content",
            "create",
            "T",
            "--type",
            "task",
            "--labels",
            "repo:spira",
            "--silent",
        ],
        None,
    );
    assert_eq!(rc, 2, "{out}");
    assert!(out.contains("issue_prefix"), "{out}");
}

#[test_id(txs80y6)]
#[test]
fn on_an_installation_with_another_prefix_a_create_gets_a_row_and_a_dep_edge_is_mirrored() {
    let Some(store) = Store::up() else { return };
    store.sql("UPDATE config SET value='zz' WHERE `key`='issue_prefix'");
    let (a, b) = (store.create_bead_under("zz"), store.create_bead_under("zz"));
    let lc = writer_lc_with(&store, "z", &[("SPIRA_ID_PREFIX", "zz")]);
    let (rc, out) = lc.settled(&["content", "dep", "add", &a, &b, "--type", "blocks"], None);
    assert!(rc == 0 && !out.contains("was not mirrored"), "({rc}) {out}");
    let (rc, listed) = lc.settled(&["content", "dep", "list", &a], None);
    assert!(rc == 0 && listed.contains(&b), "({rc}) {listed}");
    let (rc, out) = lc.settled(
        &[
            "content",
            "create",
            "T",
            "--type",
            "task",
            "--labels",
            "repo:spira",
            "--silent",
            "--body-file",
            "-",
        ],
        Some("what the bead says\n"),
    );
    assert!(rc == 0 && !out.contains("NO lifecycle row"), "({rc}) {out}");
    let id = first_line(&out);
    assert!(id.starts_with("zz-"), "{out}");
    let (rc, row) = lc.run(&["show", &id], None);
    assert!(
        rc == 0 && row.to_lowercase().contains("ready"),
        "({rc}): {row}"
    );

    let epic = store.create_bead_under("zz");
    store.sql(&format!(
        "UPDATE issues SET issue_type = 'epic' WHERE id = '{epic}'"
    ));
    let (rc, out) = lc.settled(&["create-bead", &epic, "--ready"], None);
    assert!(
        rc == 3 && out.contains("no lifecycle record"),
        "({rc}) {out}"
    );
    for args in [
        &["bd-note", &a, "a note"][..],
        &["create-ask", "zz-ask1", "--work-bead", &id],
    ] {
        let (rc, out) = lc.settled(args, None);
        assert_eq!(rc, 0, "{args:?}: {out}");
    }
    let (_, out) = lc.settled(&["bd-supersede", &a, &b], None);
    assert!(!out.contains("must be bead ids"), "{out}");
}

#[test_id(tl3v9t3)]
#[test]
fn an_installation_naming_no_prefix_is_refused_by_the_key_and_no_prefix_is_assumed() {
    let Some(store) = Store::up() else { return };
    let (a, b) = (store.create_bead(), store.create_bead());
    let lc = writer_lc_with(&store, "n", &[("SPIRA_ID_PREFIX", "")]);
    let (rc, out) = lc.settled(&["content", "dep", "add", &a, &b, "--type", "blocks"], None);
    assert!(
        out.contains("was not mirrored")
            && out.contains("exit 2: cannot tell: dep-add: SPIRA_ID_PREFIX"),
        "({rc}) {out}"
    );
}

#[test_id(t58x6n3)]
#[test]
fn the_work_door_reads_the_installations_prefix_and_refuses_by_the_key_when_it_names_none() {
    let Some(store) = Store::up() else { return };
    let verbs: [(&[&str], &str); 2] = [
        (
            &[
                "work",
                "zz-q1",
                "superseded-by",
                "sp-b2",
                "--actor",
                "builder",
            ],
            "not another bead's id",
        ),
        (
            &["work", "-", "label-add", "sp-a1", "x", "--actor", "groomer"],
            "must be a bead id",
        ),
    ];
    let zz = writer_lc_with(&store, "wz", &[("SPIRA_ID_PREFIX", "zz")]);
    let unnamed = writer_lc_with(&store, "wn", &[("SPIRA_ID_PREFIX", "")]);
    for (args, refusal) in verbs {
        let (rc, out) = zz.settled(args, None);
        let (rc, out) = zz.finished(rc, out);
        assert!(rc != 0 && out.contains(refusal), "({rc}) {out}");
        let (rc, out) = unnamed.settled(args, None);
        let (rc, out) = unnamed.finished(rc, out);
        assert!(rc == 2 && out.contains("spira.id_prefix"), "({rc}) {out}");
    }
}

#[test_id(t2itwbv)]
#[test]
fn two_creates_sent_at_once_get_two_ids_and_both_are_read() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "k");
    let args = [
        "content",
        "create",
        "the same title",
        "--type",
        "task",
        "--silent",
        "--body-file",
        "-",
    ];
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| lc.run(&args, Some("the same body\n")));
        let b = s.spawn(|| lc.run(&args, Some("the same body\n")));
        (a.join().unwrap(), b.join().unwrap())
    });
    let (a, b) = (first_line(&a.1), first_line(&b.1));
    assert!(!a.is_empty() && !b.is_empty() && a != b, "{a} {b}");
    for id in [&a, &b] {
        assert!(lc.shows(id).contains("the same body"), "{id}");
    }
}

#[test_id(t8ftyd2)]
#[test]
fn a_child_takes_the_next_number_under_its_parent() {
    let Some(store) = Store::up() else { return };
    let parent = store.create_bead();
    let lc = writer_lc(&store, "p");
    let make = || {
        let (out, children) = lc.children_of(
            "content",
            &[
                "content", "create", "a child", "--parent", &parent, "--silent",
            ],
            None,
        );
        assert_eq!(children, 0, "{out}");
        first_line(&out)
    };
    assert_eq!(
        [make(), make()],
        [format!("{parent}.1"), format!("{parent}.2")]
    );
    assert!(lc.shows(&format!("{parent}.2")).contains("a child"));
}

fn strip(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|k, v| {
                !k.ends_with("_at") && (k != "id" || matches!(v.as_str(), Some("A" | "B")))
            });
            m.values_mut().for_each(strip);
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(strip),
        _ => {}
    }
}

/// The bead as `content show --json` prints it, without its timestamps and row ids, its own id
/// written as `A` and its partner's as `B`.
fn plain(shown: &str, a: &str, b: &str) -> serde_json::Value {
    let mut v: serde_json::Value = serde_json::from_str(&shown.replace(a, "A").replace(b, "B"))
        .unwrap_or_else(|e| panic!("{e}: {shown}"));
    strip(&mut v);
    v
}

struct Twin {
    name: &'static str,
    /// SQL run first, as the state the write starts from; `@A` and `@B` stand for the beads.
    plant: &'static str,
    /// Service requests made first, for state the writer itself writes.
    before: &'static [&'static [&'static str]],
    /// The service request under test.
    request: &'static [&'static str],
    stdin: Option<&'static str>,
    method: &'static str,
    /// The event beads under `A` the write makes (`.1`, `.2`).
    kids: &'static [&'static str],
    /// The row each bead reads back as: `A`, `B`, then `kids`.
    rows: &'static [&'static str],
}

const TWINS: &[Twin] = &[
    Twin {
        name: "reopen",
        plant: "UPDATE issues SET status = 'blocked', assignee = 'bob' WHERE id = '@A'",
        before: &[],
        request: &["reopen", "A", "operator-reopen", "groomer"],
        stdin: None,
        method: "reopen",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "update --assignee",
        plant: "",
        before: &[],
        request: &["content", "update", "A", "--assignee", "bob"],
        stdin: None,
        method: "content",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","assignee":"bob","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "update --body-file -",
        plant: "",
        before: &[],
        request: &["content", "update", "A", "--body-file", "-"],
        stdin: Some("a new description\n"),
        method: "content",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","description":"a new description\n","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "close --reason",
        plant: "",
        before: &[],
        request: &["close", "A", "--reason", "it is done"],
        stdin: None,
        method: "close",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"closed","priority":2,"issue_type":"task","close_reason":"it is done","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "dep add --type blocks",
        plant: "",
        before: &[],
        request: &["content", "dep", "add", "A", "B", "--type", "blocks"],
        stdin: None,
        method: "content",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"blocks"}]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "dep remove",
        plant: "",
        before: &[&["content", "dep", "add", "A", "B", "--type", "blocks"]],
        request: &["content", "dep", "remove", "A", "B"],
        stdin: None,
        method: "content",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "dep relate",
        plant: "",
        before: &[],
        request: &["content", "dep", "relate", "A", "B"],
        stdin: None,
        method: "content",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"relates-to"}]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"B","depends_on_id":"A","type":"relates-to"}]}]"#,
        ],
    },
    Twin {
        name: "bd-supersede",
        plant: "",
        before: &[],
        request: &["bd-supersede", "A", "B"],
        stdin: None,
        method: "bd-supersede",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"closed","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"supersedes"}]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
    Twin {
        name: "set-state",
        plant: "",
        before: &[],
        request: &["content", "set-state", "A", "branch=spira/x"],
        stdin: None,
        method: "content",
        kids: &[".1"],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":["branch:spira/x"],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"title":"State change: branch → spira/x","description":"Set branch to spira/x","status":"closed","priority":4,"issue_type":"event","dependencies":[{"issue_id":"A.1","depends_on_id":"A","type":"parent-child"}],"labels":[],"parent":"A","comment_count":0}]"#,
        ],
    },
    Twin {
        name: "set-state swapping the value",
        plant: "",
        before: &[&["content", "set-state", "A", "lane=builder"]],
        request: &["content", "set-state", "A", "lane=groomer"],
        stdin: None,
        method: "content",
        kids: &[".1", ".2"],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":["lane:groomer"],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"title":"State change: lane → builder","description":"Set lane to builder","status":"closed","priority":4,"issue_type":"event","dependencies":[{"issue_id":"A.1","depends_on_id":"A","type":"parent-child"}],"labels":[],"parent":"A","comment_count":0}]"#,
            r#"[{"title":"State change: lane → groomer","description":"Changed lane from builder to groomer","status":"closed","priority":4,"issue_type":"event","dependencies":[{"issue_id":"A.2","depends_on_id":"A","type":"parent-child"}],"labels":[],"parent":"A","comment_count":0}]"#,
        ],
    },
    Twin {
        name: "set-state to the value it holds",
        plant: "",
        before: &[&["content", "set-state", "A", "lane=builder"]],
        request: &["content", "set-state", "A", "lane=builder"],
        stdin: None,
        method: "content",
        kids: &[".1"],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":["lane:builder"],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
            r#"[{"title":"State change: lane → builder","description":"Set lane to builder","status":"closed","priority":4,"issue_type":"event","dependencies":[{"issue_id":"A.1","depends_on_id":"A","type":"parent-child"}],"labels":[],"parent":"A","comment_count":0}]"#,
        ],
    },
    Twin {
        name: "duplicate",
        plant: "",
        before: &[],
        request: &["content", "duplicate", "A", "--of", "B"],
        stdin: None,
        method: "content",
        kids: &[],
        rows: &[
            r#"[{"id":"A","title":"a bead the writes land on","status":"closed","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"duplicates"}]}]"#,
            r#"[{"id":"B","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
        ],
    },
];

fn fill(words: &[&str], a: &str, b: &str) -> Vec<String> {
    words
        .iter()
        .map(|w| w.replace('A', a).replace('B', b))
        .collect()
}

/// Runs every twin of the shard: the service writes the pair, and each bead must read back as
/// the literal row. Returns the children each request started.
fn twins(store: &Store, lc: &Lc, shard: usize) -> Vec<(&'static str, i64, String)> {
    let mut children = vec![];
    for t in TWINS.iter().skip(shard).step_by(TWIN_SHARDS) {
        let (a, b) = (store.create_bead(), store.create_bead());
        if !t.plant.is_empty() {
            store.sql(&t.plant.replace("@A", &a).replace("@B", &b));
        }
        for step in t.before {
            let argv = fill(step, &a, &b);
            let (rc, out) = lc.run(&argv.iter().map(String::as_str).collect::<Vec<_>>(), None);
            assert_eq!(rc, 0, "{}: {out}", t.name);
        }
        let request = fill(t.request, &a, &b);
        let (out, n) = lc.children_of(
            t.method,
            &request.iter().map(String::as_str).collect::<Vec<_>>(),
            t.stdin,
        );
        let out = if lc.cut.load(std::sync::atomic::Ordering::Relaxed) {
            format!("{out} (cut at its deadline first)")
        } else {
            out
        };
        children.push((t.name, n, out.clone()));
        let read = |id: &str| plain(&lc.shows(id), &a, &b);
        let mut ids = vec![a.clone(), b.clone()];
        ids.extend(t.kids.iter().map(|k| format!("{a}{k}")));
        assert_eq!(
            t.rows.len().max(ids.len()),
            ids.len(),
            "{}: a row is written for each bead read",
            t.name
        );
        let mut want = t.rows.iter();
        for id in &ids {
            let mut got = read(id);
            if id.contains('.') {
                got.as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .for_each(|r| drop(r.as_object_mut().unwrap().remove("created_by")));
            }
            is_row(
                &format!("{} {}", t.name, id.replace(&a, "A").replace(&b, "B")),
                &got,
                want.next()
                    .copied()
                    .unwrap_or_else(|| panic!("{}: no row written for {id}", t.name)),
            );
        }
    }
    children
}

fn is(label: &str, got: &str, want: &str) {
    assert_eq!(got, want, "{label}");
}

fn is_row(label: &str, got: &serde_json::Value, want: &str) {
    let want: serde_json::Value =
        serde_json::from_str(want).unwrap_or_else(|e| panic!("{label}: {e}"));
    assert_eq!(*got, want, "{label}");
}

const TWIN_SHARDS: usize = 4;

fn every_twin_in_shard_starts_no_process(shard: usize) {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "t");
    for (verb, children, out) in twins(&store, &lc, shard) {
        assert_eq!(children, 0, "{verb} started a process: {out}");
    }
}

#[test_id(txw6003)]
#[test]
fn each_remaining_write_of_the_first_shard_makes_its_literal_row_in_sql_and_starts_no_process() {
    every_twin_in_shard_starts_no_process(0);
}

#[test_id(tawhoo8)]
#[test]
fn each_remaining_write_of_the_second_shard_makes_its_literal_row_in_sql_and_starts_no_process() {
    every_twin_in_shard_starts_no_process(1);
}

#[test_id(tr0yjx7)]
#[test]
fn each_remaining_write_of_the_third_shard_makes_its_literal_row_in_sql_and_starts_no_process() {
    every_twin_in_shard_starts_no_process(2);
}

#[test_id(t09gzap)]
#[test]
fn each_remaining_write_of_the_fourth_shard_makes_its_literal_row_in_sql_and_starts_no_process() {
    every_twin_in_shard_starts_no_process(3);
}

/// A create the service makes, and the row it must read back as.
const CREATES: &[(&str, &[&str], Option<&str>, &str)] = &[
    (
        "every filing flag",
        &[
            "a full bead",
            "--type",
            "bug",
            "--priority",
            "P1",
            "--labels",
            "x:1,y:2",
            "--external-ref",
            "gh-9",
            "--assignee",
            "bob",
            "--deps",
            "{B}",
            "--body-file",
            "-",
        ],
        Some("the body\n"),
        r#"[{"id":"A","title":"a full bead","description":"the body\n","status":"open","priority":1,"issue_type":"bug","assignee":"bob","created_by":"spira-lc","external_ref":"gh-9","labels":["x:1","y:2"],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"blocks"}]}]"#,
    ),
    (
        "an explicit id",
        &["an id given", "--id", "{ID}", "--labels", "z:1"],
        None,
        r#"[{"id":"A","title":"an id given","status":"open","priority":2,"issue_type":"task","created_by":"spira-lc","labels":["z:1"],"parent":null,"comment_count":0,"dependencies":[]}]"#,
    ),
    (
        "a child",
        &["a child", "--parent", "{B}"],
        None,
        r#"[{"id":"A","title":"a child","status":"open","priority":2,"issue_type":"task","created_by":"spira-lc","labels":["inherited:1"],"parent":"B","comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"parent-child"}]}]"#,
    ),
    (
        "a child that inherits no labels",
        &[
            "a child",
            "--parent",
            "{B}",
            "--no-inherit-labels",
            "--labels",
            "own:1",
        ],
        None,
        r#"[{"id":"A","title":"a child","status":"open","priority":2,"issue_type":"task","created_by":"spira-lc","labels":["own:1"],"parent":"B","comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"parent-child"}]}]"#,
    ),
    (
        "a discovered-from edge",
        &[
            "found while",
            "--deps",
            "discovered-from:{B}",
            "-d",
            "by flag",
        ],
        None,
        r#"[{"id":"A","title":"found while","description":"by flag","status":"open","priority":2,"issue_type":"task","created_by":"spira-lc","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"discovered-from"}]}]"#,
    ),
    (
        "a closed record",
        &[
            "a finding",
            "--type",
            "chore",
            "--status",
            "closed",
            "-p",
            "4",
            "--labels",
            "x:1,insight",
            "--body-file",
            "-",
        ],
        Some("the finding\n"),
        r#"[{"id":"A","title":"a finding","description":"the finding\n","status":"closed","priority":4,"issue_type":"chore","created_by":"spira-lc","labels":["insight","x:1"],"parent":null,"comment_count":0,"dependencies":[]}]"#,
    ),
];

#[test_id(ty31y7m)]
#[test]
fn a_create_makes_the_literal_row_for_every_filing_flag_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "w");
    let words = |args: &[&str], dep: &str, id: &str| -> Vec<String> {
        args.iter()
            .map(|w| w.replace("{B}", dep).replace("{ID}", id))
            .collect()
    };
    for (name, args, stdin, want) in CREATES {
        let b = store.create_bead();
        let (rc, said) = lc.run(&["content", "label", "add", &b, "inherited:1"], None);
        assert_eq!(rc, 0, "{said}");
        let mut ours = vec!["content".to_string(), "create".to_string()];
        ours.extend(words(args, &b, "sp-lcid1"));
        ours.push("--silent".into());
        let (out, children) = lc.children_of(
            "content",
            &ours.iter().map(String::as_str).collect::<Vec<_>>(),
            *stdin,
        );
        assert_eq!(children, 0, "{name} started a process: {out}");
        let a = first_line(&out);
        is(
            &format!("{name} A"),
            &plain(&lc.shows(&a), &a, &b).to_string(),
            want,
        );
    }
}

#[test_id(tk2b8ij)]
#[test]
fn a_create_prints_the_literal_row_with_json_and_the_literal_words_with_neither_flag() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "j");
    let (_, row) = lc.run(
        &[
            "content",
            "create",
            "a shown bead",
            "--priority",
            "1",
            "--json",
        ],
        None,
    );
    let mut ours: serde_json::Value =
        serde_json::from_str(row.trim_end()).unwrap_or_else(|e| panic!("{e}: {row}"));
    assert!(
        bead::parse_created_id(&row).is_some_and(|id| id == ours["id"]),
        "content::after reads the id from the row"
    );
    ours.as_object_mut().unwrap().remove("id");
    strip(&mut ours);
    is(
        "json",
        &ours.to_string(),
        r#"{"title":"a shown bead","status":"open","priority":1,"issue_type":"task","created_by":"spira-lc"}"#,
    );
    let (_, text) = lc.run(&["content", "create", "a shown bead"], None);
    let id = text
        .split_whitespace()
        .nth(3)
        .unwrap_or_default()
        .to_string();
    is(
        "text",
        &text
            .replace(&id, "ID")
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n"),
        r#"✓ Created issue: ID — a shown bead
  Priority: P2
  Status: open"#,
    );
}

#[test_id(tpe5vdv)]
#[test]
fn a_blocking_edge_blocks_its_dependent_and_closing_the_blocker_unblocks_it() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "b");
    let (a, b) = (store.create_bead(), store.create_bead());
    assert!(!store.is_blocked(&a), "nothing blocks {a} yet");
    let (out, children) = lc.children_of(
        "content",
        &["content", "dep", "add", &a, &b, "--type", "blocks"],
        None,
    );
    assert_eq!(children, 0, "{out}");
    assert!(
        store.is_blocked(&a),
        "{a} is flagged blocked by the edge the service wrote"
    );
    let (out, children) = lc.children_of("close", &["close", &b, "--reason", "done"], None);
    assert_eq!(children, 0, "{out}");
    assert!(
        !store.is_blocked(&a),
        "{a} is unblocked once its blocker closed in SQL"
    );
}

#[test_id(t6g45cq)]
#[test]
fn a_blocking_edge_on_a_parent_blocks_its_descendants_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "reach");
    let ids: Vec<String> = (0..5).map(|_| store.create_bead()).collect();
    let [a, b, c, d, e] = [&ids[0], &ids[1], &ids[2], &ids[3], &ids[4]];
    for (x, y, kind) in [
        (c, b, "parent-child"),
        (d, c, "parent-child"),
        (e, a, "blocks"),
    ] {
        let (rc, out) = lc.run(&["content", "dep", "add", x, y, "--type", kind], None);
        assert_eq!(rc, 0, "{out}");
    }
    let flagged = || -> Vec<bool> { ids[..5].iter().map(|i| store.is_blocked(i)).collect() };
    assert_eq!(
        flagged(),
        [false, false, false, false, true],
        "only E waits on A before the edge on B"
    );
    let (out, children) = lc.children_of(
        "content",
        &["content", "dep", "add", b, a, "--type", "blocks"],
        None,
    );
    assert_eq!(children, 0, "{out}");
    assert_eq!(
        flagged(),
        [false, true, true, true, true],
        "B and its descendants C and D are blocked"
    );
    let (out, children) = lc.children_of("close", &["close", a, "--reason", "done"], None);
    assert_eq!(children, 0, "{out}");
    assert_eq!(
        flagged(),
        [false, false, false, false, false],
        "closing A clears B, C, D and E"
    );
}

const NO_ROWS: &str = "key,value\n";

const WATERMARK: &str = "spira.planning_watermark";

#[test_id(tnmxdom)]
#[test]
fn the_key_value_and_memory_verbs_write_the_literal_config_rows_in_sql_and_start_no_process() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "kv");
    let door = |args: &[&str], stdin: Option<&str>| {
        let mut a = vec!["content"];
        a.extend(args);
        let (out, children) = lc.children_of("content", &a, stdin);
        assert_eq!(children, 0, "{args:?} started a process: {out}");
        out
    };
    let held = |like: &str| {
        store.dolt_sql(
            &format!("SELECT `key`, value FROM config WHERE `key` LIKE '%{like}%' ORDER BY `key`"),
            &["-r", "csv"],
        )
    };
    is(
        "kv set",
        &door(&["kv", "set", "spira.twin_a", "hello"], None),
        r#"Set spira.twin_a = hello
"#,
    );
    is(
        "kv set row",
        &held("twin_a"),
        r#"key,value
kv.spira.twin_a,hello
"#,
    );
    is(
        "kv clear",
        &door(&["kv", "clear", "spira.twin_a"], None),
        r#"Cleared spira.twin_a
"#,
    );
    assert_eq!(held("twin_a"), NO_ROWS, "the cleared key is gone");

    let text = "a memory worth keeping\nover two lines";
    for (said, row) in [
        (
            "Remembered",
            r#"Remembered [mem-a]: a memory worth keeping over two lines
"#,
        ),
        (
            "Updated",
            r#"Updated [mem-a]: a memory worth keeping over two lines
"#,
        ),
    ] {
        is(
            said,
            &door(&["remember", "--key", "mem-a"], Some(text)),
            row,
        );
        is(
            &format!("{said} row"),
            &held("mem-a"),
            r#"key,value
kv.memory.mem-a,"a memory worth keeping
over two lines"
"#,
        );
    }
    is(
        "forget",
        &door(&["forget", "mem-a"], None),
        r#"Forgot [mem-a]: a memory worth keeping over two lines
"#,
    );
    assert_eq!(held("mem-a"), NO_ROWS, "the forgotten memory is gone");
}

#[test_id(txxx5qs)]
#[test]
fn a_key_value_write_to_the_planning_watermark_is_refused_by_the_door() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "wm");
    for args in [
        ["content", "kv", "set", WATERMARK, "1"],
        ["content", "kv", "clear", WATERMARK, ""],
    ] {
        let args: Vec<&str> = args.iter().copied().filter(|a| !a.is_empty()).collect();
        let (rc, out) = lc.run(&args, None);
        assert!(
            rc != 0 && out.contains("planning watermark"),
            "{args:?}: {rc} {out}"
        );
    }
}

fn without_reason(mut shown: serde_json::Value) -> serde_json::Value {
    fn walk(v: &mut serde_json::Value) {
        match v {
            serde_json::Value::Object(m) => {
                m.remove("close_reason");
                m.values_mut().for_each(walk);
            }
            serde_json::Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut shown);
    shown
}

fn expire_gate(store: &Store, gate: &str) {
    store.sql(&format!("UPDATE issues SET created_at = UTC_TIMESTAMP() - INTERVAL 1 HOUR WHERE id = '{gate}'; CALL DOLT_COMMIT('--allow-empty', '-Am', 'expire timer gate')"));
}

const ONE_MS: u64 = 1_000_000;
const TWO_HOURS: u64 = 7_200_000_000_000;

#[test_id(ttfnncn)]
#[test]
fn a_gate_check_closes_the_timer_gates_that_expired_in_sql_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "gc");
    let a = store.create_bead();
    let g = store.gate(&a, "timer", "", ONE_MS);
    expire_gate(&store, &g);
    let pending = store.gate(&store.create_bead(), "timer", "", TWO_HOURS);
    let (out, children) = lc.children_of(
        "content",
        &["content", "gate", "check", "--type=timer"],
        None,
    );
    assert_eq!(children, 0, "the check started a process: {out}");
    assert!(
        out.contains(&format!("{g}: resolved - timer expired"))
            && (out.contains(&format!("{pending}: pending - expires in 1h59m"))
                || out.contains(&format!("{pending}: pending - expires in 2h0m0s"))),
        "{out}"
    );
    assert!(
        out.contains("Checked 2 gates: 1 resolved, 0 escalated, 0 errors"),
        "{out}"
    );
    is_row(
        "blocked bead",
        &without_reason(plain(&lc.shows(&a), &a, &g)),
        r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"blocks"}]}]"#,
    );
    is_row(
        "gate",
        &without_reason(plain(&lc.shows(&g), &a, &g)),
        r#"[{"id":"B","title":"a gate","status":"closed","priority":2,"issue_type":"gate","dependencies":[],"await_type":"timer","labels":[],"parent":null,"comment_count":0}]"#,
    );
    assert!(
        lc.shows(&g).contains("timer expired"),
        "the close reason names the expiry"
    );
    let (out, children) = lc.children_of(
        "content",
        &["content", "gate", "check", "--type", "gh:run"],
        None,
    );
    assert_eq!(
        (children, out.trim()),
        (0, "No open gates of type 'gh:run' found.")
    );
}

#[test_id(tozarv6)]
#[test]
fn a_gate_resolve_closes_the_gate_and_unblocks_what_it_blocked() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "gr");
    let a = store.create_bead();
    let g = store.gate(&a, "human", "", 0);
    let (out, children) = lc.children_of("content", &["content", "gate", "resolve", &g], None);
    assert_eq!(children, 0, "the resolve started a process: {out}");
    is(
        "said",
        &out.replace(&g, "G"),
        r#"✓ Gate resolved: G
"#,
    );
    is_row(
        "gate",
        &plain(&lc.shows(&g), &a, &g),
        r#"[{"id":"B","title":"a gate","status":"closed","priority":2,"issue_type":"gate","await_type":"human","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
    );
    is_row(
        "blocked bead",
        &plain(&lc.shows(&a), &a, &g),
        r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[{"issue_id":"A","depends_on_id":"B","type":"blocks"}]}]"#,
    );
    assert!(
        !store.is_blocked(&a),
        "{a} is still blocked by its resolved gate"
    );
}

#[test_id(txrm626)]
#[test]
fn purge_alerts_deletes_the_alerts_rows_in_sql_and_unblocks_what_they_blocked() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "pa");
    let (alert, keeper, other) = (
        store.create_bead(),
        store.create_bead(),
        store.create_bead(),
    );
    for request in [
        vec!["label", "add", &alert, "alert"],
        vec!["note", &alert, "a note"],
        vec!["dep", "add", &keeper, &alert, "--type", "blocks"],
    ] {
        let (rc, out) = lc.run(&[&["content"][..], &request].concat(), None);
        assert_eq!(rc, 0, "{request:?}: {out}");
    }
    store.sql(&format!("INSERT INTO comments (id, issue_id, author, text) VALUES (UUID(), '{alert}', 'test', 'a comment on the alert')"));
    assert!(
        store.is_blocked(&keeper),
        "{keeper} is blocked by the alert before the purge"
    );
    let purge = || lc.children_of("content", &["content", "purge-alerts", "--apply"], None);
    let (mut out, mut children) = purge();
    for _ in 0..5 {
        if !out.contains("deadline") {
            break;
        }
        (out, children) = purge();
    }
    assert_eq!(children, 0, "the purge started a process: {out}");
    assert!(out.contains("deleted them"), "{out}");
    assert_ne!(
        lc.run(&["content", "show", &alert], None).0,
        0,
        "the alert is still there"
    );
    assert!(
        lc.shows(&other).contains(&other),
        "the purge took more than the alert"
    );
    assert!(
        !store.is_blocked(&keeper),
        "{keeper} is still blocked by a bead that is gone"
    );
    is_row(
        "keeper",
        &plain(&lc.shows(&keeper), &keeper, &alert),
        r#"[{"id":"A","title":"a bead the writes land on","status":"open","priority":2,"issue_type":"task","labels":[],"parent":null,"comment_count":0,"dependencies":[]}]"#,
    );
    for table in ["labels", "comments", "dependencies", "events"] {
        assert_eq!(
            store.dolt_sql(
                &format!("SELECT COUNT(*) FROM {table} WHERE issue_id = '{alert}'"),
                &["-r", "csv"]
            ),
            "COUNT(*)\n0\n",
            "{table} still holds the alert's rows"
        );
    }
}

#[test_id(tl0szaj)]
#[test]
fn purge_alerts_with_no_writer_key_is_refused_by_the_key_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let alert = store.create_bead();
    store.sql(&format!(
        "INSERT INTO labels (issue_id, label) VALUES ('{alert}', 'alert')"
    ));
    let mut lc = Lc::new(&store, "pu", "");
    let bdq_log = lc.dir.join("bdq-argv.log");
    recording_program(&lc.dir.join("release/bin/bdq"), &bdq_log);
    provision(&lc);

    // Direct mode (an empty socket) first: no process guard hides a delete that forks.
    let direct = lc.dir.join("direct.toml");
    let served = std::fs::read_to_string(&lc.toml).unwrap();
    let socket = format!("\"{}\"", lc.dir.join("s").display());
    assert!(served.contains(&socket), "no socket to empty in {served}");
    std::fs::write(&direct, served.replace(&socket, "\"\"")).unwrap();
    let ran = lc
        .command()
        .env("SPIRA_TOML", &direct)
        .args(["content", "purge-alerts", "--apply"])
        .output()
        .expect("spira-lc runs");
    let said = String::from_utf8_lossy(&ran.stderr).into_owned();
    assert!(!bdq_log.exists(), "bdq was started for the delete: {said}");
    assert!(
        !ran.status.success() && said.contains("spira.beads_sql_writer_password_file"),
        "not refused by the key: {said}"
    );

    // The export is named to the second and never overwritten, so the next leg needs it gone.
    for export in std::fs::read_dir(lc.dir.join("run"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("purge-alerts-"))
    {
        std::fs::remove_file(export.path()).unwrap();
    }

    lc.serve();
    let (rc, out, children) =
        lc.refused_of("content", &["content", "purge-alerts", "--apply"], None);
    assert_ne!(rc, 0, "the purge was accepted: {out}");
    assert_eq!(children, 0, "the purge started a process: {out}");
    assert!(!bdq_log.exists(), "bdq was started for a refused purge");
    assert!(
        out.contains("spira.beads_sql_writer_password_file"),
        "the refusal did not name the key: {out}"
    );
    assert!(
        lc.shows(&alert).contains(&alert),
        "a refused purge deleted the alert"
    );
}

/// Two beads whose `is_blocked` flags disagree with the graph: `blocked` has a blocker and a
/// flag of 0, `free` has no blocker and a flag of 1.
fn stale_pair(store: &Store, lc: &Lc) -> (String, String, String) {
    let (blocked, blocker, free) = (
        store.create_bead(),
        store.create_bead(),
        store.create_bead(),
    );
    let (rc, out) = lc.run(
        &[
            "content", "dep", "add", &blocked, &blocker, "--type", "blocks",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    store.sql(&format!("UPDATE issues SET is_blocked = 0 WHERE id = '{blocked}'; UPDATE issues SET is_blocked = 1 WHERE id = '{free}'; CALL DOLT_COMMIT('--allow-empty', '-Am', 'plant stale flags')"));
    (blocked, blocker, free)
}

#[test_id(t0y6hdk)]
#[test]
fn recompute_blocked_repairs_stale_flags_and_says_so_in_sql_and_starts_no_process() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "rb");
    let (blocked, _, free) = stale_pair(&store, &lc);
    assert!(
        !store.is_blocked(&blocked) && store.is_blocked(&free),
        "the flags are stale"
    );
    let (out, children) = lc.children_of("content", &["content", "recompute-blocked"], None);
    assert_eq!(children, 0, "the recompute started a process: {out}");
    assert!(
        store.is_blocked(&blocked) && !store.is_blocked(&free),
        "the flags follow the graph once the service recomputed"
    );
    is(
        "said",
        &out,
        r#"Recomputed is_blocked: 2 row(s) corrected.
"#,
    );
    assert_eq!(
        lc.run(&["content", "recompute-blocked"], None).1,
        "is_blocked already consistent — nothing to recompute.\n"
    );
}

#[test_id(tljrx4z)]
#[test]
fn a_gate_check_over_a_github_gate_is_refused_rather_than_forked() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "gh");
    let a = store.create_bead();
    store.gate(&a, "gh:run", "1", 0);
    let (rc, out, children) = lc.refused_of(
        "content",
        &["content", "gate", "check", "--type=gh:run"],
        None,
    );
    assert_ne!(rc, 0, "the service asks GitHub for no one: {out}");
    assert_eq!(children, 0, "{out}");
}

/// A `bd`, first on the PATH under test, that records every argv it is run with and refuses:
/// nothing under test may start it.
fn recording_bd(dir: &Path, log: &Path) -> String {
    let path = dir.join("bdpath/bd");
    std::fs::create_dir_all(dir.join("bdpath")).unwrap();
    recording_program(&path, log);
    path.display().to_string()
}

fn recording_program(path: &Path, log: &Path) {
    testkit::write_exe(
        path,
        &format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 1\n", log.display()),
    );
}

/// One `admin-store` run as an operator or script makes it: `(exit, stdout, stderr)`.
fn admin_store(lc: &Lc, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut child = lc
        .command()
        .arg("admin-store")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spira-lc runs");
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), stdin.as_bytes()).unwrap();
    let out = child.wait_with_output().expect("spira-lc runs");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test_id(t8g40bl)]
#[test]
fn admin_store_sql_ping_and_config_answer_from_the_server_and_start_no_bd() {
    let Some(store) = Store::up() else { return };
    let lc = Lc::new(&store, "as", "");
    assert!(Command::new(&lc.bd)
        .args(["sql", "planted"])
        .output()
        .is_ok());
    assert!(
        std::fs::read_to_string(&lc.bd_log)
            .unwrap_or_default()
            .contains("planted"),
        "the recorder must see a planted bd before its silence means anything"
    );
    std::fs::remove_file(&lc.bd_log).unwrap();

    let bead = store.create_bead();
    let ping = admin_store(&lc, &["ping"], "");
    let one = admin_store(
        &lc,
        &["sql"],
        &format!("select count(*) from issues where id = '{bead}';\n"),
    );
    let table = admin_store(
        &lc,
        &["sql"],
        &format!("select id, defer_until, 'two\\nlines' as t from issues where id = '{bead}'"),
    );
    let json = admin_store(
        &lc,
        &["sql", "--json"],
        &format!("select id, defer_until from issues where id = '{bead}'"),
    );
    let none = admin_store(
        &lc,
        &["sql"],
        "select id from issues where id = 'sp-absent'",
    );
    let none_json = admin_store(
        &lc,
        &["sql", "--json"],
        "select id from issues where id = 'sp-absent'",
    );
    let ddl = admin_store(
        &lc,
        &["sql"],
        "alter table issues add constraint spira_priority_range check (priority between 0 and 4);",
    );
    let unset = admin_store(&lc, &["config", "get", "status.custom"], "");
    let set_status = admin_store(
        &lc,
        &["config", "set", "status.custom", "approved,retired"],
        "",
    );
    let status = admin_store(&lc, &["config", "get", "status.custom"], "");
    let status_table = || {
        store
            .dolt_sql(
                "SELECT name, category FROM custom_statuses ORDER BY name",
                &["-r", "csv"],
            )
            .lines()
            .skip(1)
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let first_statuses = status_table();
    let reset_status = admin_store(
        &lc,
        &[
            "config",
            "set",
            "status.custom",
            "retired, review:active,it's",
        ],
        "",
    );
    let respelled = admin_store(&lc, &["config", "get", "status.custom"], "");
    let second_statuses = status_table();
    let repeated = admin_store(
        &lc,
        &[
            "config",
            "set",
            "status.custom",
            "review : active,,review : active,",
        ],
        "",
    );
    let repeated_statuses = status_table();
    let emptied = admin_store(&lc, &["config", "set", "status.custom", ""], "");
    let emptied_value = admin_store(&lc, &["config", "get", "status.custom"], "");
    let emptied_statuses = status_table();
    let set_first = admin_store(&lc, &["config", "set", "types.custom", "event,gate"], "");
    let set_types = admin_store(
        &lc,
        &["config", "set", "types.custom", "gate, proposal,it's"],
        "",
    );
    let types = admin_store(&lc, &["config", "get", "types.custom"], "");
    let argv = std::fs::read_to_string(&lc.bd_log).unwrap_or_default();
    assert!(argv.is_empty(), "admin-store started bd: {argv}");

    for (name, (rc, _, err)) in [
        ("ping", &ping),
        ("one", &one),
        ("table", &table),
        ("json", &json),
        ("none", &none),
        ("none_json", &none_json),
        ("ddl", &ddl),
        ("unset", &unset),
        ("set_status", &set_status),
        ("status", &status),
        ("reset_status", &reset_status),
        ("respelled", &respelled),
        ("repeated", &repeated),
        ("emptied", &emptied),
        ("emptied_value", &emptied_value),
        ("set_first", &set_first),
        ("set_types", &set_types),
        ("types", &types),
    ] {
        assert_eq!(*rc, 0, "{name}: {err}");
    }
    assert_eq!(ping.1.lines().nth(2), Some("1"), "{}", ping.1);
    assert_eq!(one.1.lines().count(), 3, "{}", one.1);
    assert_eq!(one.1.lines().nth(2), Some("1"), "{}", one.1);
    let lines: Vec<&str> = table.1.lines().collect();
    assert_eq!(
        lines.len(),
        3,
        "a header, a rule, one line per row: {}",
        table.1
    );
    assert_eq!(
        lines[0].split('|').map(str::trim).collect::<Vec<_>>(),
        ["id", "defer_until", "t"]
    );
    assert!(
        !lines[1].is_empty() && lines[1].chars().all(|c| c == '-' || c == '+'),
        "{}",
        table.1
    );
    assert_eq!(
        lines[2].split('|').map(str::trim).collect::<Vec<_>>(),
        [bead.as_str(), "", "two lines"]
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&json.1).unwrap(),
        serde_json::json!([{ "id": bead, "defer_until": null }])
    );
    assert_eq!(
        (none.1.as_str(), none_json.1.trim(), ddl.1.as_str()),
        ("", "[]", "")
    );
    assert!(store.sql_said("select constraint_name from information_schema.table_constraints where constraint_type = 'CHECK'").contains("spira_priority_range"));
    assert_eq!(unset.1, "status.custom (not set)\n");
    assert_eq!(status.1, "approved,retired\n");
    assert_eq!(
        first_statuses,
        ["approved,unspecified", "retired,unspecified"]
    );
    assert_eq!(
        second_statuses,
        ["it's,unspecified", "retired,unspecified", "review,active"]
    );
    assert_eq!(respelled.1, "retired, review:active,it's\n");
    assert_eq!(repeated_statuses, ["review,active"]);
    assert_eq!(emptied_statuses, Vec::<String>::new());
    assert_eq!(emptied_value.1, "\n");
    assert_eq!(types.1, "gate, proposal,it's\n");
    let listed = store.dolt_sql(
        "SELECT name FROM custom_types ORDER BY name",
        &["-r", "csv"],
    );
    assert_eq!(
        listed.lines().skip(1).collect::<Vec<_>>(),
        ["gate", "it's", "proposal"],
        "{listed}"
    );

    store.sql("DROP TABLE custom_types");
    let (rc, _, err) = admin_store(&lc, &["config", "set", "types.custom", "event"], "");
    assert_eq!(rc, 0, "a store with no custom_types table: {err}");
    assert_eq!(
        admin_store(&lc, &["config", "get", "types.custom"], "").1,
        "event\n"
    );

    store.sql("DROP TABLE custom_statuses");
    let (rc, _, err) = admin_store(&lc, &["config", "set", "status.custom", "approved"], "");
    assert_eq!(rc, 0, "a store with no custom_statuses table: {err}");
    assert_eq!(
        admin_store(&lc, &["config", "get", "status.custom"], "").1,
        "approved\n"
    );
}

#[test_id(toqt39a)]
#[test]
fn admin_store_check_names_each_column_the_reads_or_writer_lack_and_cannot_tell_without_a_server() {
    let Some(store) = Store::up() else { return };
    let lc = Lc::new(&store, "ac", "");
    let whole = admin_store(&lc, &["check"], "");
    assert_eq!((whole.0, whole.1.as_str()), (0, ""), "{}", whole.2);

    store.sql("ALTER TABLE comments DROP COLUMN author");
    let read = admin_store(&lc, &["check"], "");
    assert_eq!(
        (read.0, read.1.as_str()),
        (1, "comments.author\n"),
        "a column the reads need: {}",
        read.2
    );
    store.sql("ALTER TABLE issues DROP COLUMN row_lock");
    let both = admin_store(&lc, &["check"], "");
    assert_eq!(
        (both.0, both.1.as_str()),
        (1, "comments.author\nissues.row_lock\n"),
        "and one only the writer needs: {}",
        both.2
    );

    let toml = std::fs::read_to_string(&lc.toml).unwrap();
    let closed = toml.replace(&store.port, "1");
    assert_ne!(closed, toml, "the config names the server's port");
    std::fs::write(&lc.toml, closed).unwrap();
    let (rc, out, err) = admin_store(&lc, &["check"], "");
    assert_eq!((rc, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("unreachable at 127.0.0.1:1:"), "{err}");
    assert!(!lc.bd_log.exists(), "the check started bd");
}

#[test_id(tjofiw4)]
#[test]
fn a_failed_admin_store_statement_exits_non_zero_with_the_servers_error() {
    let Some(store) = Store::up() else { return };
    let lc = Lc::new(&store, "af", "");
    let (rc, out, err) = admin_store(&lc, &["sql"], "select * from no_such_table");
    assert_eq!(rc, 3, "the server refused it: {out}{err}");
    assert!(
        err.contains("no_such_table") && err.contains("Error "),
        "{err}"
    );
    assert_eq!(out, "");
}

#[test_id(tktq8jo)]
#[test]
fn changed_after_lists_a_bead_whose_only_change_is_a_label_add_and_not_an_untouched_one() {
    let Some(store) = Store::up() else { return };
    let (labelled, untouched) = (store.create_bead(), store.create_bead());
    store.sql(
        "UPDATE issues SET created_at = '2026-01-01 00:00:00', updated_at = '2026-01-01 00:00:00'",
    );
    let lc = writer_lc(&store, "ca");
    let (rc, out) = lc.settled(
        &["content", "label", "add", &labelled, "writes:changed"],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    let (rc, out) = lc.settled(
        &[
            "content",
            "list",
            "--changed-after",
            "2026-06-01T00:00:00Z",
            "--brief",
            "--all",
            "--limit",
            "0",
            "--json",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains(&labelled) && !out.contains(&untouched),
        "{out}"
    );
    let (rc, out) = lc.settled(
        &[
            "content",
            "list",
            "--updated-after",
            "2026-06-01T00:00:00Z",
            "--all",
            "--limit",
            "0",
            "--json",
        ],
        None,
    );
    assert!(
        rc == 0 && !out.contains(&labelled),
        "the label add left updated_at alone ({rc}): {out}"
    );
}

#[test_id(t0ius1m)]
#[test]
fn changed_after_lists_a_bead_whose_only_change_is_a_comment_and_a_changed_bead_of_a_hidden_type() {
    let Some(store) = Store::up() else { return };
    let (commented, untouched, blocked) = (
        store.create_bead(),
        store.create_bead(),
        store.create_bead(),
    );
    let gate = store.gate(&blocked, "human", "", 0);
    store.sql(
        "UPDATE issues SET created_at = '2026-01-01 00:00:00', updated_at = '2026-01-01 00:00:00'",
    );
    store.sql(&format!(
        "UPDATE issues SET updated_at = '2026-07-01 00:00:00' WHERE id = '{gate}'"
    ));
    let lc = writer_lc(&store, "cc");
    let (rc, out) = lc.settled(&["content", "comments", "add", &commented, "a word"], None);
    assert_eq!(rc, 0, "{out}");
    let (rc, out) = lc.settled(
        &[
            "content",
            "list",
            "--changed-after",
            "2026-06-01T00:00:00Z",
            "--brief",
            "--all",
            "--limit",
            "0",
            "--json",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains(&commented) && out.contains(&gate) && !out.contains(&untouched),
        "{out}"
    );
}

#[test_id(tmm0xec)]
#[test]
fn changed_after_lists_a_closed_bead_marked_a_duplicate_or_superseded_after_the_instant() {
    let Some(store) = Store::up() else { return };
    let (duplicate, superseded, of) = (
        store.create_bead(),
        store.create_bead(),
        store.create_bead(),
    );
    store.sql(&format!("UPDATE issues SET status = 'closed', closed_at = '2026-01-01 00:00:00' WHERE id IN ('{duplicate}', '{superseded}')"));
    store.sql(
        "UPDATE issues SET created_at = '2026-01-01 00:00:00', updated_at = '2026-01-01 00:00:00'",
    );
    let lc = writer_lc(&store, "cd");
    for write in [
        &["content", "duplicate", &duplicate, "--of", &of][..],
        &["bd-supersede", &superseded, &of],
    ] {
        let (rc, out) = lc.settled(write, None);
        assert_eq!(rc, 0, "{out}");
    }
    let (rc, out) = lc.settled(
        &[
            "content",
            "list",
            "--changed-after",
            "2026-06-01T00:00:00Z",
            "--brief",
            "--all",
            "--limit",
            "0",
            "--json",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains(&duplicate) && out.contains(&superseded),
        "{out}"
    );
}

#[test_id(tuf1yb2)]
#[test]
fn changed_after_bounds_every_source_by_its_window_in_the_index_on_a_store_never_analyzed() {
    let Some(store) = Store::up() else { return };
    let digits = "(SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9)";
    store.sql(&format!("INSERT INTO issues (id, title, description, design, acceptance_criteria, notes, created_at, updated_at) SELECT CONCAT('sp-w', x), 't', '', '', '', '', TIMESTAMPADD(MINUTE, x, '2026-05-01 00:00:00'), TIMESTAMPADD(MINUTE, x, '2026-05-01 00:00:00') FROM (SELECT a.n + 10 * b.n + 100 * c.n AS x FROM {digits} a, {digits} b, {digits} c) q"));
    store.sql("INSERT INTO events (id, issue_id, event_type, actor, created_at) SELECT UUID(), id, 'claimed', 'a', created_at FROM issues");
    store.sql("INSERT INTO comments (id, issue_id, author, text, created_at) SELECT UUID(), id, 'a', 'c', created_at FROM issues");
    let mut lc = Lc::with_keys(&store, "cx", "", &[("SPIRA_SLOW_QUERY_MS", "0")]);
    provision(&lc);
    // As a populated store may already be: an index leading with the column whose name sorts after
    // bd's `(status, updated_at)`, made after its rows, and no ANALYZE.
    store.sql("CREATE INDEX idx_issues_updated_at ON issues (updated_at)");
    lc.admin("admin-ensure-indexes");
    lc.serve();
    let (rc, out) = lc.settled(
        &[
            "content",
            "list",
            "--changed-after",
            "2026-05-01T16:00:00Z",
            "--brief",
            "--all",
            "--limit",
            "0",
            "--json",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains("\"sp-w999\"") && !out.contains("\"sp-w1\""),
        "{out}"
    );
    let (rc, out) = lc.settled(
        &[
            "content",
            "list",
            "--changed-after",
            "2026-05-01T16:00:00Z",
            "--changed-before",
            "2026-05-01T16:30:00Z",
            "--brief",
            "--all",
            "--limit",
            "0",
            "--json",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains("\"sp-w970\"") && !out.contains("\"sp-w999\""),
        "{out}"
    );
    let log = lc.dir.join("run/slow-queries.log");
    let window_reads = || -> Vec<String> {
        let said = std::fs::read_to_string(&log).unwrap_or_default();
        said.lines()
            .filter_map(|l| l.split('\t').nth(4))
            .filter(|q| q.contains("_at > ?"))
            .map(str::to_string)
            .collect()
    };
    let mut polls = 0;
    while window_reads().is_empty()
        || !std::fs::read_to_string(&log)
            .unwrap_or_default()
            .contains("\tREQUEST")
    {
        polls += 1;
        assert!(polls < 3_000, "no windowed statement in {}", log.display());
        std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the slow log, the signal waited on
    }
    let mut tables = std::collections::BTreeSet::new();
    // The index's name alone proves nothing: a walk of the whole of it, filtered afterwards, names it too.
    let bounded_by_window = |plan: &str, table: &str| {
        let column = if table == "issues" {
            "updated_at"
        } else {
            "created_at"
        };
        plan.contains(&format!("IndexedTableAccess({table})"))
            && plan.contains(&format!("index: [{table}.{column}"))
            && plan.contains("filters: [{(2026-05-01 16:00:00")
    };
    let whole_walk = store.dolt_sql(
        "EXPLAIN PLAN SELECT id FROM issues ORDER BY updated_at",
        &["-r", "csv"],
    );
    assert!(
        whole_walk.contains("index: [issues.updated_at")
            && !bounded_by_window(&whole_walk, "issues"),
        "{whole_walk}"
    );
    for shape in window_reads() {
        let mut ends = ["'2026-05-01 16:00:00'", "'2026-05-01 16:30:00'"].into_iter();
        let statement = shape
            .split('?')
            .enumerate()
            .map(|(i, part)| {
                if i == 0 {
                    part.to_string()
                } else {
                    format!("{}{part}", ends.next().unwrap())
                }
            })
            .collect::<String>();
        let plan = store.dolt_sql(&format!("EXPLAIN PLAN {statement}"), &["-r", "csv"]);
        for table in ["issues", "events", "comments"] {
            if shape.contains(&format!(".{table} WHERE")) {
                assert!(bounded_by_window(&plan, table), "{statement}\n{plan}");
                tables.insert((table, shape.matches('?').count()));
            }
        }
    }
    let tables: Vec<_> = tables.into_iter().collect();
    assert_eq!(
        tables,
        [
            ("comments", 1),
            ("comments", 2),
            ("events", 1),
            ("events", 2),
            ("issues", 1),
            ("issues", 2)
        ]
    );
}

#[test_id(tenai7j)]
#[test]
fn a_read_after_cut_reads_is_answered_because_their_statements_ended_with_them() {
    // Some hold a session at the cut and the rest are waiting for one.
    const TWICE_THE_READER_SESSIONS: usize = 8;
    let Some(store) = Store::up() else { return };
    let digits = "(SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9)";
    store.sql(&format!("INSERT INTO issues (id, title, description, design, acceptance_criteria, notes) SELECT CONCAT('sp-s', x), 't', REPEAT('a', 60000), '', '', 'zz' FROM (SELECT a.n + 10 * b.n + 100 * c.n AS x FROM {digits} a, {digits} b, {digits} c) q"));
    let bead = store.create_bead();
    let mut lc = Lc::with_keys(
        &store,
        "cut",
        "",
        &[("SPIRA_LC_REQUEST_DEADLINE_MS", "1000")],
    );
    provision(&lc);
    lc.serve();
    let (rc, out) = lc.settled(&["content", "label", "list", &bead, "--json"], None);
    assert_eq!(rc, 0, "the quick read is answered on an idle store: {out}");
    // Every word is found only in the last column searched, so each is looked for in every long text before it.
    let slow = vec!["zz"; 600].join(" ");
    let running = || {
        store
            .dolt_sql("SHOW PROCESSLIST", &["-r", "csv"])
            .matches("LOCATE(")
            .count()
    };
    std::thread::scope(|s| {
        let reads: Vec<_> = (0..TWICE_THE_READER_SESSIONS)
            .map(|_| s.spawn(|| lc.run(&["content", "search", &slow, "--all", "--json"], None)))
            .collect();
        // The zero below is believed only from a match that has found a search in flight.
        while running() == 0 {
            assert!(
                !reads.iter().all(|r| r.is_finished()),
                "no slow search was ever seen on the server"
            );
            std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the process list, the signal waited on
        }
        for read in reads {
            let (rc, out) = read.join().unwrap();
            assert!(
                rc == 2 && out.contains("deadline"),
                "a slow read is cut: {rc} {out}"
            );
        }
    });
    let (rc, out) = lc.run(&["content", "label", "list", &bead, "--json"], None);
    assert_eq!(rc, 0, "the next read waited behind the cut ones: {out}");
    let mut polls = 0;
    while running() > 0 {
        polls += 1;
        assert!(
            polls < 100,
            "a cut read's statement is still running on the server"
        );
        std::thread::sleep(Duration::from_millis(10)); // clock-safe: polls the process list, the signal waited on
    }
}

#[test_id(tu3jyzu)]
#[test]
fn a_planning_write_moves_the_kv_watermark_in_sql_and_starts_no_bd_kv() {
    let Some(store) = Store::up() else { return };
    let writer = store.dir.join("writer.credential");
    let mut lc = Lc::new(&store, "k", &writer.display().to_string());
    let (bd, log) = (lc.bd.clone(), lc.bd_log.clone());
    provision(&lc);
    lc.admin("admin-provision-writer");
    lc.serve();
    assert!(Command::new(&bd)
        .args(["kv", "set", "planted", "1"])
        .output()
        .is_ok());
    assert!(
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .any(|l| l.starts_with("kv ")),
        "the recorder must see a planted bd kv before its silence means anything"
    );
    std::fs::remove_file(&log).unwrap();
    let (rc, out) = lc.run(&["plan", "stamp"], None);
    assert_eq!(rc, 0, "{out}");
    let want = serde_json::from_str::<serde_json::Value>(out.trim()).unwrap()["watermark"]
        .as_u64()
        .expect("a watermark");
    let mut last = String::new();
    for _ in 0..600 {
        last = lc
            .run(&["content", "kv", "get", "spira.planning_watermark"], None)
            .1;
        if last.trim() == want.to_string() {
            let argv = std::fs::read_to_string(&log).unwrap_or_default();
            assert!(
                !argv
                    .lines()
                    .any(|l| l.starts_with("-C") && l.contains(" kv ") || l.starts_with("kv ")),
                "lc-serve ran bd kv: {argv}"
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(50)); // clock-safe: polls the store, the signal waited on
    }
    panic!("kv never reached {want}: {last}");
}

#[test_id(t0m04je)]
#[test]
fn a_write_the_writers_grants_deny_names_its_verb_the_missing_grant_and_the_provisioning_verb() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "d");
    let (a, b) = (store.create_bead(), store.create_bead());
    store.sql("REVOKE INSERT, UPDATE, DELETE ON sptest.dependencies FROM 'spira_lc'@'%'");
    let (rc, out) = lc.settled(&["content", "dep", "add", &a, &b, "--type", "blocks"], None);
    assert_eq!(rc, 2, "{out}");
    for part in [
        "dep add",
        "INSERT",
        "dependencies",
        "spira-lc admin-provision-writer",
    ] {
        assert!(out.contains(part), "{part} is not in the answer: {out}");
    }
    let (_, edges) = lc.settled(&["content", "dep", "list", &a], None);
    assert!(!edges.contains(&b), "a refused write left an edge: {edges}");
    lc.admin("admin-provision-writer");
    let (rc, out) = lc.settled(&["content", "dep", "add", &a, &b, "--type", "blocks"], None);
    assert_eq!(rc, 0, "{out}");
    assert!(
        lc.settled(&["content", "dep", "list", &a], None)
            .1
            .contains(&b),
        "the re-provisioned writer wrote no edge"
    );
}

/// A `watchd` on the release tool path that appends its argv, one line per call, to the returned file.
fn recording_watchd(lc: &Lc) -> PathBuf {
    let log = lc.dir.join("watchd-argv.log");
    let path = lc.dir.join("release/bin/watchd");
    std::fs::write(
        &path,
        format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n", log.display()),
    )
    .unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    log
}

fn provisioned_lc_with_watchd(store: &Store, name: &str) -> (Lc, PathBuf) {
    let writer = store.dir.join(format!("{name}.writer"));
    let lc = Lc::new(store, name, &writer.display().to_string());
    provision(&lc);
    lc.admin("admin-provision-writer");
    let log = recording_watchd(&lc);
    (lc, log)
}

#[test_id(tdn0akz)]
#[test]
fn a_writer_that_lost_a_grant_is_named_on_stderr_and_pages_no_process_without_changing_a_grant() {
    let Some(store) = Store::up() else { return };
    let (mut lc, log) = provisioned_lc_with_watchd(&store, "g");
    store.sql("REVOKE INSERT, UPDATE, DELETE ON sptest.dependencies FROM 'spira_lc'@'%'");
    let before = store.sql_said("SHOW GRANTS FOR 'spira_lc'@'%'");
    let said = lc.serve_said();
    assert!(
        said.contains("dependencies") && said.contains("admin-provision-writer"),
        "{said}"
    );
    assert!(
        !log.exists(),
        "{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    let (out, children) = lc.children_of("writer-grants", &["writer-grants"], None);
    assert_eq!(children, 0, "{out}");
    let verdict: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(verdict["writer"], true, "{out}");
    assert_eq!(
        verdict["missing"],
        serde_json::json!(["dependencies"]),
        "{out}"
    );
    assert!(verdict["error"].is_null(), "{out}");
    assert!(verdict["checked_at"].as_u64().is_some(), "{out}");
    assert_eq!(
        store.sql_said("SHOW GRANTS FOR 'spira_lc'@'%'"),
        before,
        "the check changed the writer's grants"
    );
}

#[test_id(tmte5ub)]
#[test]
fn a_fully_provisioned_writer_says_nothing_and_pages_nobody_at_start() {
    let Some(store) = Store::up() else { return };
    let (mut lc, log) = provisioned_lc_with_watchd(&store, "q");
    let before = store.sql_said("SHOW GRANTS FOR 'spira_lc'@'%'");
    let said = lc.serve_said();
    assert!(
        !said.contains("writer lacks") && !said.contains("cannot check"),
        "{said}"
    );
    assert!(
        !log.exists(),
        "{}",
        std::fs::read_to_string(&log).unwrap_or_default()
    );
    let verdict: serde_json::Value =
        serde_json::from_str(&lc.settled(&["writer-grants"], None).1).unwrap();
    assert_eq!(verdict["writer"], true);
    assert_eq!(verdict["missing"], serde_json::json!([]));
    assert!(verdict["error"].is_null());
    assert_eq!(store.sql_said("SHOW GRANTS FOR 'spira_lc'@'%'"), before);
}

/// A port in front of the store that refuses every connection until it is opened.
struct Gate {
    port: u16,
    store: String,
    open: Option<(
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::thread::JoinHandle<()>,
    )>,
}

impl Gate {
    fn shut(store: &Store) -> Gate {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        Gate {
            port,
            store: format!("127.0.0.1:{}", store.port),
            open: None,
        }
    }

    fn open(&mut self) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", self.port)).unwrap();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (stopped, store) = (stop.clone(), self.store.clone());
        let accepting = std::thread::spawn(move || {
            for client in listener.incoming() {
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let (client, server) = (
                    client.unwrap(),
                    std::net::TcpStream::connect(&store).unwrap(),
                );
                for (mut from, mut to) in [
                    (client.try_clone().unwrap(), server.try_clone().unwrap()),
                    (server, client),
                ] {
                    std::thread::spawn(move || {
                        let _ = std::io::copy(&mut from, &mut to);
                        let _ = to.shutdown(std::net::Shutdown::Both);
                    });
                }
            }
        });
        self.open = Some((stop, accepting));
    }

    fn close(&mut self) {
        let Some((stop, accepting)) = self.open.take() else {
            return;
        };
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(("127.0.0.1", self.port));
        accepting.join().unwrap();
    }
}

#[test_id(to5saz1)]
#[test]
fn a_verdict_taken_while_the_content_store_refused_is_taken_again_once_it_answers() {
    let Some(store) = Store::up() else { return };
    let id = store.create_bead();
    let mut gate = Gate::shut(&store);
    let broker = testkit::broker::Broker::up();
    let keys = [
        ("SPIRA_BEADS_SQL_PORT", gate.port.to_string()),
        ("SPIRA_BROKER_SOCKET", broker.socket().display().to_string()),
    ];
    let mut lc = Lc::with_keys(
        &store,
        "rg",
        &store.dir.join("rg.writer").display().to_string(),
        &keys.each_ref().map(|(k, v)| (*k, v.as_str())),
    );
    gate.open();
    provision(&lc);
    lc.admin("admin-provision-writer");
    gate.close();
    let (said, mut stderr) = lc.serve_listening();
    assert!(
        said.contains("cannot check the content writer's grants"),
        "{said}"
    );
    let refused: serde_json::Value =
        serde_json::from_str(&lc.settled(&["writer-grants"], None).1).unwrap();
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|e| e.contains("Connection refused")),
        "{refused}"
    );
    gate.open();
    lc.shows(&id);
    let (mut line, mut after) = (String::new(), String::new());
    while !line.contains("writer grants checked again") {
        line.clear();
        assert!(
            stderr.read_line(&mut line).unwrap() > 0,
            "the server never checked again: {after}"
        );
        after.push_str(&line);
    }
    std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::sink()));
    let told = testkit::broker::Subscriber::to(broker.socket(), &["serve/writer-grants"]).recv();
    assert_eq!(told.topic, "serve/writer-grants");
    assert!(
        serde_json::from_slice::<serde_json::Value>(&told.payload).unwrap()["at"]
            .as_u64()
            .is_some()
    );
    let verdict: serde_json::Value =
        serde_json::from_str(&lc.settled(&["writer-grants"], None).1).unwrap();
    assert!(verdict["error"].is_null(), "{verdict}");
    assert_eq!(
        (&verdict["writer"], &verdict["missing"]),
        (&serde_json::json!(true), &serde_json::json!([])),
        "{verdict}"
    );
}

#[test_id(txyxnuc)]
#[test]
fn a_served_verdict_that_names_a_missing_grant_stands_after_the_store_answers_again() {
    let Some(store) = Store::up() else { return };
    let id = store.create_bead();
    let (mut lc, _) = provisioned_lc_with_watchd(&store, "kept");
    store.sql("REVOKE INSERT, UPDATE, DELETE ON sptest.dependencies FROM 'spira_lc'@'%'");
    lc.serve();
    lc.admin("admin-provision-writer");
    lc.shows(&id);
    let verdict: serde_json::Value =
        serde_json::from_str(&lc.settled(&["writer-grants"], None).1).unwrap();
    assert_eq!(
        verdict["missing"],
        serde_json::json!(["dependencies"]),
        "{verdict}"
    );
}

#[test_id(tp7wq2k)]
#[test]
fn serve_loads_the_filing_policy_before_it_says_ready() {
    let Some(store) = Store::up() else { return };
    let mut lc = Lc::new(
        &store,
        "pl",
        &store.dir.join("pl.writer").display().to_string(),
    );
    provision(&lc);
    lc.admin("admin-provision-writer");
    let said = lc.serve_said();
    assert!(
        said.lines().any(|l| l.contains(" start-up policy ")),
        "{said}"
    );
    assert!(!said.contains("filing policy is unloaded"), "{said}");
}

const DEP_TITLE: &str = "the follow-up a review rewrites";
const OPEN_LINE: &str = "Open: should the follow-up wait for the migration?";

struct Review {
    request: String,
    dependent: String,
}

/// A Skuld review request WORKING under persona skuld, holding a draft for the one follow-up that
/// waits on it; `claim_dependent` puts a live claim on that follow-up.
fn review_of(store: &Store, lc: &Lc, draft: &str, claim_dependent: bool) -> Review {
    let write = |args: &[&str], stdin: Option<&str>| {
        let (rc, out) = lc.settled(args, stdin);
        assert_eq!(rc, 0, "{args:?}: {out}");
        first_line(&out)
    };
    let request = write(
        &[
            "content",
            "create",
            "review the follow-up",
            "--silent",
            "--labels",
            "draft",
        ],
        None,
    );
    let dependent = write(
        &[
            "content",
            "create",
            DEP_TITLE,
            "--silent",
            "-d",
            "the follow-up as filed",
        ],
        None,
    );
    write(
        &[
            "content", "dep", "add", &dependent, &request, "--type", "blocks",
        ],
        None,
    );
    let note = format!("### Draft: {DEP_TITLE}\n\n{draft}\n")
        .replace('\\', "\\\\")
        .replace('\'', "''");
    store.sql(&format!(
        "UPDATE issues SET notes = '{}' WHERE id = '{request}'",
        note.replace('\n', "\\n")
    ));
    for id in [&request, &dependent] {
        let (rc, out) = lc.run(&["create-bead", id, "--ready"], None);
        assert_eq!(rc, 0, "create-bead {id}: {out}");
    }
    let claim = |who: &str, persona: &str| {
        format!(
            r#"{{"Claim":{{"holder":"{who}","lease_until":4102444800,"persona":"{persona}"}}}}"#
        )
    };
    let event = |id: &str, kind: String| {
        lc.run(
            &[
                "event",
                "bead",
                id,
                "--expect",
                "READY",
                "--version",
                "0",
                "--actor",
                "test",
                "--kind",
                &kind,
            ],
            None,
        )
    };
    let (rc, out) = event(&request, claim("skuld-1", "skuld"));
    assert_eq!(rc, 0, "claiming the request: {out}");
    if claim_dependent {
        let (rc, out) = event(&dependent, claim("dwarf-1", "builder"));
        assert_eq!(rc, 0, "claiming the follow-up: {out}");
    }
    Review { request, dependent }
}

fn done(lc: &Lc, review: &Review) -> (i32, String, i64) {
    lc.refused_of(
        "work",
        &[
            "work",
            &review.request,
            "done",
            "--delivers",
            "x",
            "--actor",
            "skuld",
        ],
        None,
    )
}

fn description_of(lc: &Lc, id: &str) -> String {
    let shown: serde_json::Value =
        serde_json::from_str(&lc.shows(id)).unwrap_or_else(|e| panic!("{id}: {e}"));
    let one = shown.as_array().map_or(&shown, |a| &a[0]);
    one["description"].as_str().unwrap_or_default().to_string()
}

fn state_of(lc: &Lc, id: &str) -> String {
    lc.run(&["show", id], None).1.to_uppercase()
}

/// A `deck` checkout whose `main` holds `files`, and the repo map naming it.
fn deck_map(store: &Store, files: &[(&str, &str)]) -> String {
    let root = store.dir.join("deck");
    std::fs::create_dir_all(root.join(".spira")).unwrap();
    for (path, text) in files {
        std::fs::write(root.join(path), text).unwrap();
    }
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-q", "--allow-empty", "-m", "fixture"]);
    let map = store.dir.join("deck.repos");
    std::fs::write(&map, format!("deck|{}|push|main\n", root.display())).unwrap();
    map.display().to_string()
}

#[test_id(tt4hd8p)]
#[test]
fn a_skuld_request_done_with_drafts_dispatches_a_steward_only_where_the_repo_has_a_brief() {
    let Some(store) = Store::up() else { return };
    for (name, files, dispatched) in [
        (
            "briefed",
            &[(".spira/product.md", "## Purpose\n")][..],
            true,
        ),
        ("bare", &[][..], false),
    ] {
        std::fs::remove_dir_all(store.dir.join("deck")).ok();
        let map = deck_map(&store, files);
        let lc = writer_lc_with(&store, name, &[("SPIRA_REPO_MAP", &map)]);
        let filed = lc.dir.join("filed");
        testkit::write_exe(
            lc.dir.join("release/bin/bead.sh"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {}\ncat >/dev/null\necho sp-pass\n",
                filed.display()
            ),
        );
        let write = |args: &[&str], stdin: Option<&str>| {
            let (rc, out) = lc.settled(args, stdin);
            assert_eq!(rc, 0, "{args:?}: {out}");
            first_line(&out)
        };
        let request = write(
            &[
                "content",
                "create",
                "the ask",
                "--silent",
                "--labels",
                "draft,repo:deck",
            ],
            None,
        );
        write(&["create-bead", &request, "--ready"], None);
        write(
            &["content", "note", &request, "--stdin"],
            Some("### Draft: A\n\n## Build\nthe A thing\n\nDepends: none\n"),
        );
        write(
            &[
                "event",
                "bead",
                &request,
                "--expect",
                "READY",
                "--version",
                "0",
                "--actor",
                "test",
                "--kind",
                r#"{"Claim":{"holder":"skuld-1","lease_until":4102444800,"persona":"skuld"}}"#,
            ],
            None,
        );
        let (rc, said) = lc.settled(
            &[
                "work",
                &request,
                "done",
                "--delivers",
                "1 draft",
                "--actor",
                "skuld",
            ],
            None,
        );
        let (rc, out) = lc.finished(rc, said);
        assert_eq!(rc, 0, "{name}: {out}");
        assert!(state_of(&lc, &request).contains("DONE"), "{name}: {out}");
        let calls = std::fs::read_to_string(&filed).unwrap_or_default();
        assert_eq!(
            calls.contains(&format!(
                "file Steward pass: {request} --for steward --repo deck"
            )),
            dispatched,
            "{name}: {calls}"
        );
        assert_eq!(
            lc.shows(&request).contains("sp-pass@"),
            dispatched,
            "{name}"
        );
        if !dispatched {
            continue;
        }
        let pass = write(
            &[
                "content",
                "create",
                "Steward pass",
                "--silent",
                "--labels",
                "steward,repo:deck",
                "-d",
                &format!("Request: {request}\nRepo: deck\nReady: 1\n"),
            ],
            None,
        );
        let say = |args: &[&str]| {
            let mut argv = vec!["work", &pass, "verdict"];
            argv.extend(args);
            argv.extend(["--actor", "steward"]);
            let (rc, said) = lc.settled(&argv, None);
            lc.finished(rc, said)
        };
        let (rc, out) = say(&["A", "return", "--quote", "the A thing", "--stdin", "no"]);
        assert_eq!(rc, 3, "{out}");
        assert!(out.contains("cites none"), "{out}");
        let (rc, out) = say(&[
            "A",
            "return",
            "--quote",
            "the A thing",
            "--stdin",
            "brief: \"## Purpose\"",
        ]);
        assert_eq!(rc, 0, "{out}");
        let calls = std::fs::read_to_string(&filed).unwrap_or_default();
        assert!(
            calls.contains("file Redraft: A --for skuld --repo deck --priority"),
            "{calls}"
        );
        let held = lc.shows(&request);
        assert!(
            held.contains("skuld_declined.") && held.contains("steward_verdict."),
            "{held}"
        );
    }
}

#[test_id(t9m3e3p)]
#[test]
fn work_done_on_a_review_replaces_the_followups_body_and_notes_its_open_line_in_process() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "rv1");
    let r = review_of(
        &store,
        &lc,
        &format!("the drafted body\n\n{OPEN_LINE}"),
        false,
    );
    let (rc, out, children) = done(&lc, &r);
    assert_eq!((rc, children), (0, 0), "{out}");
    assert_eq!(
        description_of(&lc, &r.dependent).trim_end(),
        format!("Drafted by Skuld: {}\n\nthe drafted body", r.request)
    );
    assert_eq!(lc.shows(&r.dependent).matches(OPEN_LINE).count(), 1);
    assert!(
        state_of(&lc, &r.request).contains("DONE"),
        "{}",
        state_of(&lc, &r.request)
    );
    let request_row: serde_json::Value = serde_json::from_str(&lc.shows(&r.request)).unwrap();
    let request_row = request_row.as_array().map_or(&request_row, |a| &a[0]);
    assert_eq!(
        request_row["metadata"][::bead::draft_key(::bead::DraftMark::Filed, DEP_TITLE)].as_str(),
        Some(r.dependent.as_str()),
        "{request_row}"
    );

    let head = format!("### Draft: {DEP_TITLE}");
    let notes_of = |id: &str| {
        let shown: serde_json::Value = serde_json::from_str(&lc.shows(id)).unwrap();
        let one = shown.as_array().map_or(&shown, |a| &a[0]);
        one["notes"].as_str().unwrap_or_default().to_string()
    };
    let note = |id: &str, text: &str| {
        lc.children_of("content", &["content", "note", id, "--stdin"], Some(text))
    };
    note(&r.request, &format!("{head}\n\nsecond text\n"));
    let held = notes_of(&r.request);
    assert_eq!(held.matches(&head).count(), 1, "{held}");
    assert!(
        held.contains("second text") && !held.contains("the drafted body"),
        "{held}"
    );
    note(&r.request, "### Draft: another title\n\nother text\n");
    let held = notes_of(&r.request);
    assert_eq!(held.matches("### Draft:").count(), 2, "{held}");
    assert!(
        held.contains("second text") && held.contains("other text"),
        "{held}"
    );
}

#[test_id(tap1p35)]
#[test]
fn a_draft_the_statute_guard_refuses_leaves_the_followup_and_the_request_untouched() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "rv2");
    let r = review_of(&store, &lc, "a plan that uses the forbidden phrase", false);
    let (rc, out, _) = done(&lc, &r);
    assert_ne!(rc, 0, "{out}");
    assert!(
        out.starts_with("cannot tell:") && out.contains("law-fixture-forbids-the-phrase"),
        "{out}"
    );
    assert_eq!(
        description_of(&lc, &r.dependent).trim(),
        "the follow-up as filed"
    );
    assert!(state_of(&lc, &r.request).contains("WORKING"));
}

#[test_id(t3pdn0c)]
#[test]
fn a_draft_for_a_claimed_followup_is_refused_naming_the_claim() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "rv3");
    let r = review_of(&store, &lc, "the drafted body", true);
    let (rc, out, _) = done(&lc, &r);
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains("is claimed by"), "{out}");
    assert_eq!(
        description_of(&lc, &r.dependent).trim(),
        "the follow-up as filed"
    );
    assert!(state_of(&lc, &r.request).contains("WORKING"));
}

#[test_id(t609ew0)]
#[test]
fn a_repeat_after_a_partial_application_closes_the_request_and_leaves_one_open_note() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "rv4");
    let r = review_of(
        &store,
        &lc,
        &format!("the drafted body\n\n{OPEN_LINE}"),
        false,
    );
    let body = format!("Drafted by Skuld: {}\n\nthe drafted body", r.request);
    lc.children_of(
        "content",
        &["content", "update", &r.dependent, "--body-file", "-"],
        Some(&body),
    );
    lc.children_of(
        "content",
        &["content", "note", &r.dependent, "--stdin"],
        Some(OPEN_LINE),
    );
    let (rc, out, children) = done(&lc, &r);
    assert_eq!((rc, children), (0, 0), "{out}");
    assert_eq!(lc.shows(&r.dependent).matches(OPEN_LINE).count(), 1);
    assert!(state_of(&lc, &r.request).contains("DONE"));
}

fn verdict_of(lc: &Lc, id: &str) -> (String, Option<String>) {
    let (rc, out) = lc.run(&["claimable"], None);
    assert_eq!(rc, 0, "{out}");
    let all: serde_json::Value =
        serde_json::from_str(&out).unwrap_or_else(|_| panic!("claimable: {out}"));
    let row = all["beads"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["bead_id"] == id)
        .unwrap_or_else(|| panic!("{id} not judged: {out}"));
    (
        row["verdict"].as_str().unwrap().to_string(),
        row["blocker"].as_str().map(str::to_string),
    )
}

fn filed(lc: &Lc, parent: Option<&str>) -> String {
    let mut args = vec![
        "content",
        "create",
        "a work item",
        "--type",
        "task",
        "--labels",
        "repo:spira,spira",
        "--silent",
    ];
    args.extend(parent.into_iter().flat_map(|p| ["--parent", p]));
    first_line(&lc.run(&args, None).1)
}

#[test_id(toqvt2k)]
#[test]
fn a_child_waits_for_its_own_parent_through_dep_add_and_stops_waiting_through_dep_remove() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "ownparent");
    let parent = filed(&lc, None);
    let child = filed(&lc, Some(&parent));
    let other = filed(&lc, None);
    assert_eq!(verdict_of(&lc, &child).0, "claimable");
    let (rc, out) = lc.run(
        &["content", "dep", "add", &child, &parent, "--type", "blocks"],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        verdict_of(&lc, &child),
        ("blocked".to_string(), Some(parent.clone()))
    );
    assert_eq!(verdict_of(&lc, &parent).0, "claimable");
    let (rc, out) = lc.run(&["content", "dep", "remove", &child, &parent], None);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(verdict_of(&lc, &child).0, "claimable");
    let shown: serde_json::Value = serde_json::from_str(&lc.shows(&child)).unwrap();
    let shown = shown.as_array().map_or(&shown, |a| &a[0]);
    assert_eq!(shown["parent"], parent.as_str());
    assert_eq!(
        lc.run(&["content", "dep", "add", &child, &other], None).0,
        0
    );
    assert_eq!(
        verdict_of(&lc, &child),
        ("blocked".to_string(), Some(other.clone()))
    );
    assert_eq!(
        lc.run(&["content", "dep", "remove", &child, &other], None)
            .0,
        0
    );
    assert_eq!(verdict_of(&lc, &child).0, "claimable");
}

#[test_id(tsproa1)]
#[test]
fn a_dep_add_bd_would_refuse_says_which_condition_and_leaves_the_edges_unchanged() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "refusals");
    let grand = filed(&lc, None);
    let parent = filed(&lc, Some(&grand));
    let child = filed(&lc, Some(&parent));
    let (a, b, x, y) = (
        filed(&lc, None),
        filed(&lc, None),
        filed(&lc, None),
        filed(&lc, None),
    );
    let ghost = format!("{grand}-nosuch");
    assert_eq!(
        lc.run(
            &["content", "dep", "add", &a, &b, "--type", "relates-to"],
            None
        )
        .0,
        0
    );
    assert_eq!(lc.run(&["content", "dep", "add", &x, &y], None).0, 0);
    let edges = || {
        [&grand, &parent, &child, &a, &b, &x, &y]
            .map(|i| lc.shows(i).split_whitespace().collect::<String>())
    };
    let before = edges();
    let cases: [(&[&str], &str); 7] = [
        (
            &["dep", "add", &child, &parent, "--type", "relates-to"],
            "`dep remove",
        ),
        (&["dep", "add", &a, &a], "itself"),
        (&["dep", "add", &parent, &child], "descendant"),
        (&["dep", "add", &child, &grand], "not its direct parent"),
        (&["dep", "add", &a, &ghost], "not a known item"),
        (&["dep", "add", &a, &b], "already has a relates-to edge"),
        (&["dep", "add", &y, &x], "dependency cycle"),
    ];
    for (words, said) in cases {
        let mut args = vec!["content"];
        args.extend(words);
        let (rc, out) = lc.run(&args, None);
        assert_eq!(rc, 1, "{words:?}: {out}");
        assert!(out.contains(said), "{words:?}: {out}");
        for id in &words[2..4] {
            assert!(out.contains(id), "{words:?} names {id}: {out}");
        }
    }
    assert_eq!(edges(), before);
}

#[test_id(tc4xb9l)]
#[test]
fn admin_create_beads_makes_a_store_the_content_verbs_work_on_and_a_second_run_changes_nothing() {
    let Some(mut store) = Store::empty() else {
        return;
    };
    let beads = store.dir.join("fresh_db");
    std::fs::create_dir_all(&beads).unwrap();
    store.db = beads.display().to_string();
    let writer = store.dir.join("writer.credential");
    let mut lc = Lc::new(&store, "n", &writer.display().to_string());
    let create = |lc: &Lc, prefix: &str, database: &str| {
        let out = lc
            .command()
            .args([
                "admin-create-beads",
                "--prefix",
                prefix,
                "--host",
                "127.0.0.1",
                "--port",
                &store.port,
                "--database",
                database,
            ])
            .output()
            .expect("spira-lc runs");
        (
            out.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    };
    let (rc, out) = create(&lc, "sp", "fresh_db");
    assert_eq!(rc, 0, "{out}");
    let metadata = beads.join(".beads/metadata.json");
    let wrote = std::fs::read_to_string(&metadata).expect("metadata.json is written");
    assert!(
        wrote.contains("\"dolt_database\": \"fresh_db\"")
            && wrote.contains(&format!("\"dolt_server_port\": {}", store.port)),
        "{wrote}"
    );
    // The DDL's own seed row says `sp`, so only another prefix shows the verb sets it.
    let elsewhere = store.dir.join("other_db");
    store.db = elsewhere.display().to_string();
    let other = Lc::new(&store, "o", "");
    let (rc, out) = create(&other, "zz", "other_db");
    assert_eq!(rc, 0, "{out}");
    let said = store.dolt_sql(
        "SELECT value FROM other_db.config WHERE `key` = 'issue_prefix'",
        &["-r", "csv"],
    );
    assert_eq!(said.lines().nth(1), Some("zz"), "{said}");

    let state = || {
        store.dolt_sql("SELECT (SELECT commit_hash FROM fresh_db.dolt_log LIMIT 1) AS head, (SELECT COUNT(*) FROM fresh_db.dolt_status) AS dirty, (SELECT value FROM fresh_db.config WHERE `key` = 'issue_prefix') AS prefix", &["-r", "csv"])
    };
    let first = state();
    assert!(
        first.trim_end().ends_with(",0,sp"),
        "committed, with its prefix: {first}"
    );

    let (rc, out) = create(&lc, "sp", "fresh_db");
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("nothing changed"), "{out}");
    assert_eq!(state(), first);
    assert_eq!(std::fs::read_to_string(&metadata).unwrap(), wrote);

    let (rc, out) = create(&lc, "yy", "fresh_db");
    assert_eq!(rc, 3, "another prefix is not this store: {out}");
    assert!(out.contains("\"sp\"") && out.contains("\"yy\""), "{out}");
    store.sql(
        "CREATE DATABASE half_made; CREATE TABLE half_made.issues (id varchar(255) PRIMARY KEY)",
    );
    let (rc, out) = create(&lc, "zz", "half_made");
    assert_eq!(rc, 3, "{out}");
    assert!(
        out.contains("half_made") && out.contains("partial") && out.contains("comments"),
        "{out}"
    );
    assert_eq!(std::fs::read_to_string(&metadata).unwrap(), wrote);

    // The two calls install makes on a store: its wait, and its bead count.
    let asks = |args: &[&str], stdin: &str| {
        let mut child = lc
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spira-lc runs");
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), stdin.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    asks(&["admin-store", "ping"], "");
    assert_eq!(
        asks(
            &["admin-store", "sql", "--json"],
            "SELECT COUNT(*) AS n FROM issues"
        ),
        r#"[{"n":"0"}]"#
    );

    provision(&lc);
    lc.admin("admin-provision-writer");
    lc.serve();
    let make = |title: &str| {
        first_line(
            &lc.children_of(
                "content",
                &[
                    "content",
                    "create",
                    title,
                    "--type",
                    "task",
                    "--labels",
                    "repo:spira",
                    "--silent",
                    "--body-file",
                    "-",
                ],
                Some("a body\n"),
            )
            .0,
        )
    };
    let (a, b) = (make("the first"), make("the second"));
    assert!(
        a.starts_with("sp-") && b.starts_with("sp-") && a != b,
        "{a} {b}"
    );
    lc.children_of(
        "content",
        &["content", "note", &a, "a note on the new store"],
        None,
    );
    lc.children_of("content", &["content", "dep", "add", &a, &b], None);
    let shown = lc.shows(&a);
    assert!(
        shown.contains("a note on the new store") && shown.contains(&b),
        "{shown}"
    );
    lc.children_of("close", &["close", &b, "--reason", "done"], None);
    // A bead with its lifecycle row has its store close written by the settler after the reply.
    let mut last = String::new();
    for _ in 0..600 {
        last = lc.run(&["content", "show", &b, "--json"], None).1;
        if last.contains("\"status\":\"closed\"") {
            break;
        }
        std::thread::sleep(Duration::from_millis(50)); // clock-safe: polls the store, the signal waited on
    }
    assert!(last.contains("\"status\":\"closed\""), "{last}");
    lc.children_of(
        "content",
        &["content", "remember", "--key", "a-key"],
        Some("what is remembered"),
    );
    let kept = lc
        .children_of("content", &["content", "memories", "--json"], None)
        .0;
    assert!(kept.contains("what is remembered"), "{kept}");
}

#[test_id(tvrt4wg)]
#[test]
fn work_blocked_delivers_a_classed_sectioned_ask_and_holds_the_bead_ask() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc(&store, "wb");
    // mail resolves `spira-lc` in its release before it takes the declared socket.
    std::os::unix::fs::symlink(
        testkit::bin_exe("spira-lc"),
        lc.dir.join("release/bin/spira-lc"),
    )
    .unwrap();
    let (rc, out) = lc.run(
        &[
            "content",
            "create",
            "the bead that gets blocked",
            "--silent",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    let id = first_line(&out);
    let (rc, out) = lc.run(&["create-bead", &id, "--ready"], None);
    assert_eq!(rc, 0, "{out}");
    let claim = r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
    let (rc, out) = lc.run(
        &[
            "event",
            "bead",
            &id,
            "--expect",
            "READY",
            "--version",
            "0",
            "--actor",
            "test",
            "--kind",
            claim,
        ],
        None,
    );
    assert_eq!(rc, 0, "claiming: {out}");
    let holds = || -> Vec<String> {
        let (rc, out) = lc.run(&["show", &id], None);
        assert_eq!(rc, 0, "{out}");
        let shown: serde_json::Value =
            serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        serde_json::from_str(
            shown["bead"]["holds"]
                .as_str()
                .unwrap_or_else(|| panic!("no holds: {out}")),
        )
        .unwrap()
    };
    assert!(holds().is_empty(), "held before it asked: {:?}", holds());

    let (question, default, why) = (
        "Should retired branches be kept for a week?",
        "keep them for a week",
        "it sets how long work is retained",
    );
    let (rc, out) = lc.settled(
        &[
            "work",
            &id,
            "blocked",
            question,
            "--default",
            default,
            "--class",
            "policy",
            "--class-basis",
            why,
            "--read",
            "no statute sets a retention time",
            "--actor",
            "builder",
        ],
        None,
    );
    let (rc, out) = lc.finished(rc, out);
    assert_eq!(
        (rc, out.trim()),
        (0, format!("ask filed; hold applied for {id}").as_str()),
        "{out}"
    );

    let delivered: Vec<PathBuf> = std::fs::read_dir(lc.dir.join("mail/operator/new"))
        .expect("an operator mailbox")
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(delivered.len(), 1, "{delivered:?}");
    let message = std::fs::read_to_string(&delivered[0]).unwrap();
    let (headers, body) = message.split_once("\n\n").expect("headers, then a body");
    let header = |name: &str| {
        headers
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("no {name}: {headers}"))
    };
    assert_eq!(header("X-Spira-Kind"), "question");
    assert_eq!(header("X-Spira-Default"), default);
    assert_eq!(header("X-Spira-Work-Bead"), id);
    let sections =
        format!("## Question\n{question}\n\n## Default\n{default}\n\n## Class basis\n{why}\n\n## What was read\nno statute sets a retention time\n");
    assert!(body.contains(&sections), "{body}");

    let decision = header("X-Spira-Bead");
    assert_ne!(decision, id, "the thread bead is the ask's own");
    let shown: serde_json::Value = serde_json::from_str(&lc.shows(decision)).unwrap();
    let shown = shown.as_array().map_or(&shown, |a| &a[0]);
    let description = shown["description"].as_str().unwrap_or_default();
    assert!(
        description.lines().any(|l| l == "Class: policy"),
        "{description}"
    );
    let configured = std::fs::read_to_string(&lc.toml).unwrap();
    let ask_label = configured
        .lines()
        .find_map(|l| l.strip_prefix("ask_label = "))
        .expect("the fixture declares ask_label")
        .trim_matches('"')
        .to_string();
    let labels: Vec<&str> = shown["labels"]
        .as_array()
        .expect("labels")
        .iter()
        .filter_map(|l| l.as_str())
        .collect();
    for want in [ask_label, format!("work-bead:{id}")] {
        assert!(labels.contains(&want.as_str()), "no {want} in {labels:?}");
    }
    assert_eq!(holds(), ["ask"]);
}

/// `bead.sh` on the service's PATH, as the release ships it: the real `bead` over this tree's home.
fn filing_through_the_real_bead(lc: &Lc) {
    for program in ["spira-lc", "spira-config"] {
        std::os::unix::fs::symlink(
            testkit::bin_exe(program),
            lc.dir.join("release/bin").join(program),
        )
        .unwrap();
    }
    let shim = format!(
        "#!/bin/sh\nexec {} --home {} \"$@\"\n",
        testkit::bin_exe("bead").display(),
        lc.home.display()
    );
    testkit::write_exe(lc.dir.join("release/bin/bead.sh"), &shim);
}

#[test_id(tut0k5f)]
#[test]
fn a_closed_create_sets_closed_at_and_files_no_lifecycle_row() {
    let Some(store) = Store::up() else { return };
    let writer = store.dir.join("insight.writer");
    let map = spira_config::process::fixture_filing_repo_map(&store.dir, &["spira"])
        .display()
        .to_string();
    let mut lc = Lc::with_keys(
        &store,
        "insight",
        &writer.display().to_string(),
        &[("SPIRA_REPO_MAP", &map)],
    );
    provision(&lc);
    lc.admin("admin-provision-writer");
    filing_through_the_real_bead(&lc);
    lc.serve();
    let args = [
        "work",
        "-",
        "file",
        "an insight worth keeping",
        "--kind",
        "insight",
        "--repo",
        "spira",
        "--body-file",
        "-",
        "--stdin",
        "what was learned\n",
        "--actor",
        "groomer",
    ];
    let (rc, out) = lc.settled(&args, None);
    let (rc, out) = lc.finished(rc, out);
    assert_eq!(rc, 0, "{out}");
    let id = first_line(&out);
    assert!(id.starts_with("sp-"), "{out}");
    let row = store.sql_said(&format!("SELECT CONCAT_WS('|', status, closed_at IS NOT NULL, priority) AS row_is FROM issues WHERE id = '{id}'"));
    assert!(row.contains("closed|1|4"), "{row}");
    let labels = store.sql_said(&format!("SELECT label FROM labels WHERE issue_id = '{id}'"));
    assert!(labels.contains("insight"), "{labels}");
    let (rc, out) = lc.run(&["show", &id], None);
    assert_ne!(rc, 0, "a closed record has no lifecycle row: {out}");

    let open = first_line(
        &lc.run(&["content", "create", "an open one", "--silent"], None)
            .1,
    );
    let (rc, out) = lc.run(&["content", "update", &open, "--status", "closed"], None);
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains("not `--status`"), "{out}");
    let held = store.sql_said(&format!("SELECT CONCAT_WS('|', status, closed_at IS NOT NULL) AS row_is FROM issues WHERE id = '{open}'"));
    assert!(
        held.contains("open|0"),
        "a refused close writes nothing, and an open create has no closed_at: {held}"
    );
}

#[test_id(t7up6y3)]
#[test]
fn a_followup_files_at_p3_and_goes_higher_only_with_a_statement_its_review_reads() {
    let Some(store) = Store::up() else { return };
    let writer = store.dir.join("rank.writer");
    let map = spira_config::process::fixture_filing_repo_map(&store.dir, &["spira"])
        .display()
        .to_string();
    let mut lc = Lc::with_keys(
        &store,
        "rank",
        &writer.display().to_string(),
        &[("SPIRA_REPO_MAP", &map)],
    );
    provision(&lc);
    lc.admin("admin-provision-writer");
    filing_through_the_real_bead(&lc);
    lc.serve();
    let sent = |args: &[&str]| {
        let (rc, out) = lc.settled(args, None);
        lc.finished(rc, out)
    };
    let ok = |args: &[&str]| {
        let (rc, out) = sent(args);
        assert_eq!(rc, 0, "{args:?}: {out}");
        out
    };
    let bound = first_line(&ok(&[
        "content",
        "create",
        "a builder's own bead",
        "--silent",
        "--labels",
        "repo:spira",
    ]));
    ok(&["create-bead", &bound, "--ready", "--repo", "spira"]);
    let request = |title: &'static str, flags: &[&str]| -> Vec<String> {
        let mut args = vec![
            "work",
            &bound,
            "file-followup",
            title,
            "--for",
            "builder",
            "--repo",
            "spira",
        ];
        args.extend_from_slice(flags);
        args.extend([
            "--body-file",
            "-",
            "--stdin",
            "## Build\nthe artifact, in spira-lc\n",
            "--actor",
            "builder",
        ]);
        args.iter().map(|a| a.to_string()).collect()
    };
    let file = |title: &'static str, flags: &[&str]| {
        let args = request(title, flags);
        let out = ok(&args.iter().map(String::as_str).collect::<Vec<_>>());
        let review = out
            .lines()
            .nth(1)
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or_else(|| panic!("no review filed: {out}"))
            .to_string();
        (first_line(&out), review)
    };
    let shown = |id: &str| {
        let shown: serde_json::Value = serde_json::from_str(&lc.shows(id)).unwrap();
        shown
            .as_array()
            .map_or_else(|| shown.clone(), |a| a[0].clone())
    };

    let (plain, plain_review) = file("A tidy of x", &[]);
    assert_eq!(
        (
            shown(&plain)["priority"].as_i64(),
            shown(&plain_review)["priority"].as_i64()
        ),
        (Some(3), Some(3))
    );

    let blocks = format!("blocks {plain} from landing");
    let (urgent, urgent_review) = file("Fix y", &["--priority", "1", "--blocks", &blocks]);
    let item = shown(&urgent);
    assert_eq!(
        (
            item["priority"].as_i64(),
            shown(&urgent_review)["priority"].as_i64()
        ),
        (Some(1), Some(1)),
        "{item}"
    );
    let notes = item["notes"].as_str().unwrap_or_default();
    assert!(
        notes.contains(&format!(
            "Filed at P1 by builder from {bound}: blocks: {blocks}"
        )),
        "{notes}"
    );
    let asked = shown(&urgent_review)["description"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(
        asked.contains(&format!("\nPriority: P1 — blocks: {blocks}\n")),
        "{asked}"
    );

    let waiting = || {
        let listed = ok(&[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--json",
            "--actor",
            "skuld",
        ]);
        serde_json::from_str::<Vec<serde_json::Value>>(&listed)
            .unwrap()
            .len()
    };
    let before = waiting();
    let args = request("Fix z", &["--priority", "1"]);
    let (rc, out) = sent(&args.iter().map(String::as_str).collect::<Vec<_>>());
    assert_ne!(rc, 0, "{out}");
    assert!(
        out.contains("--blocks") && out.contains("--defect"),
        "{out}"
    );
    assert_eq!(waiting(), before, "a refusal files nothing");
}

#[test_id(t7vy84h)]
#[test]
fn a_filing_never_takes_another_partitions_bead_of_the_same_title_for_its_own() {
    let Some(store) = Store::up() else { return };
    let writer = store.dir.join("partition.writer");
    let map = spira_config::process::fixture_filing_repo_map(&store.dir, &["spira"])
        .display()
        .to_string();
    let mut lc = Lc::with_keys(
        &store,
        "partition",
        &writer.display().to_string(),
        &[
            ("SPIRA_REPO_MAP", &map),
            ("SPIRA_INCIDENT_LABEL", "fixture-alarm"),
        ],
    );
    provision(&lc);
    lc.admin("admin-provision-writer");
    filing_through_the_real_bead(&lc);
    lc.serve();
    let ok = |args: &[&str], stdin: Option<&str>| {
        let (rc, out) = lc.settled(args, stdin);
        let (rc, out) = lc.finished(rc, out);
        assert_eq!(rc, 0, "{args:?}: {out}");
        out
    };
    let shown = |id: &str| {
        let shown: serde_json::Value = serde_json::from_str(&lc.shows(id)).unwrap();
        shown
            .as_array()
            .map_or_else(|| shown.clone(), |a| a[0].clone())
    };
    let kept = |id: &str| {
        let row = shown(id);
        ["description", "labels", "dependencies", "notes"].map(|k| row[k].clone())
    };
    let body = "## Build\nthe artifact, in spira-lc\n";
    let file_with = |title: &str, to: &[&str], body: &str| {
        let mut args = vec!["work", "-", "file", title];
        args.extend_from_slice(to);
        args.extend(["--body-file", "-", "--stdin", body, "--actor", "ops"]);
        first_line(&ok(&args, None))
    };
    let file = |title: &str, to: &[&str]| file_with(title, to, body);
    // A changed body is a new request id, so only the lookup can answer with the first bead.
    let retried = "## Build\nthe artifact, sent again\n";

    let incident = first_line(&ok(
        &[
            "content",
            "create",
            "a refusal by reconcile",
            "--labels",
            "fixture-alarm,repo:spira",
            "--silent",
        ],
        None,
    ));
    let before = kept(&incident);
    let item = file(
        "a refusal by reconcile",
        &["--for", "builder", "--repo", "spira"],
    );
    assert_ne!(item, incident);
    assert_eq!(kept(&incident), before, "the incident is untouched");
    let filed = shown(&item);
    assert!(
        filed["description"]
            .as_str()
            .unwrap_or_default()
            .contains("the artifact, in spira-lc"),
        "{filed}"
    );
    let labels: Vec<&str> = filed["labels"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l.as_str())
        .collect();
    assert!(
        labels.contains(&"plan")
            && labels.contains(&"repo:spira")
            && !labels.contains(&"fixture-alarm"),
        "{labels:?}"
    );
    assert_eq!(
        file_with(
            "a refusal by reconcile",
            &["--for", "builder", "--repo", "spira"],
            retried
        ),
        item,
        "a retry is answered with the filing's own bead"
    );

    store.sql("INSERT INTO custom_types (name) VALUES ('escalation')");
    let waiting = file(
        "a waiting outcome",
        &["--for", "builder", "--repo", "spira"],
    );
    let before = kept(&waiting);
    let record = file("a waiting outcome", &["--kind", "escalation"]);
    assert_ne!(record, waiting);
    assert_eq!(kept(&waiting), before, "the waiting item is untouched");
    assert_eq!(
        file_with("a waiting outcome", &["--kind", "escalation"], retried),
        record,
        "a record's retry is answered with the record"
    );
}

#[test_id(t3xplmr)]
#[test]
fn a_second_filing_of_a_waiting_outcome_is_folded_into_the_first_and_leaves_no_new_row() {
    let Some(store) = Store::up() else { return };
    let writer = store.dir.join("fold.writer");
    let map = spira_config::process::fixture_filing_repo_map(&store.dir, &["spira"])
        .display()
        .to_string();
    let mut lc = Lc::with_keys(
        &store,
        "fold",
        &writer.display().to_string(),
        &[("SPIRA_REPO_MAP", &map)],
    );
    provision(&lc);
    lc.admin("admin-provision-writer");
    filing_through_the_real_bead(&lc);
    lc.serve();
    let ok = |args: &[&str], stdin: Option<&str>| {
        let (rc, out) = lc.settled(args, stdin);
        let (rc, out) = lc.finished(rc, out);
        assert_eq!(rc, 0, "{args:?}: {out}");
        out
    };
    let claim = |id: &str, persona: &str| {
        let kind = format!(
            r#"{{"Claim":{{"holder":"{persona}-{id}","lease_until":4102444800,"persona":"{persona}"}}}}"#
        );
        let (rc, out) = lc.run(&["show", id], None);
        assert_eq!(rc, 0, "{out}");
        let shown: serde_json::Value = serde_json::from_str(&out).unwrap();
        let version = shown["bead"]["version"].to_string().replace('"', "");
        ok(
            &[
                "event",
                "bead",
                id,
                "--expect",
                "READY",
                "--version",
                &version,
                "--actor",
                "test",
                "--kind",
                &kind,
            ],
            None,
        );
    };
    let builder = || {
        let id = first_line(&ok(
            &[
                "content",
                "create",
                "a builder's own bead",
                "--silent",
                "--labels",
                "repo:spira",
            ],
            None,
        ));
        ok(&["create-bead", &id, "--ready", "--repo", "spira"], None);
        claim(&id, "builder");
        id
    };
    let file = |bound: &str, title: &str| {
        let out = ok(
            &[
                "work",
                bound,
                "file-followup",
                title,
                "--for",
                "builder",
                "--repo",
                "spira",
                "--body-file",
                "-",
                "--stdin",
                "## Build\nthe artifact, in spira-lc\n",
                "--actor",
                "builder",
            ],
            None,
        );
        let followup = first_line(&out);
        let request = out
            .lines()
            .nth(1)
            .and_then(|l| l.split_whitespace().next())
            .unwrap_or_else(|| panic!("no review filed: {out}"))
            .to_string();
        (followup, request)
    };
    let review = |request: &str, note: &str| {
        claim(request, "skuld");
        ok(
            &[
                "work", request, "note", "-", "--stdin", note, "--actor", "skuld",
            ],
            None,
        );
        lc.settled(
            &[
                "work",
                request,
                "done",
                "--delivers",
                "x",
                "--actor",
                "skuld",
            ],
            None,
        )
    };
    let field = |id: &str, key: &str| {
        let shown: serde_json::Value = serde_json::from_str(&lc.shows(id)).unwrap();
        let one = shown.as_array().map_or(&shown, |a| &a[0]);
        one[key].as_str().unwrap_or_default().to_string()
    };

    let b0 = builder();
    let (f1, s1) = file(&b0, "Fix x");
    let (rc, out) = review(&s1, "### Draft: Fix x\n\n## Outcome\nx is fixed\n");
    assert_eq!(rc, 0, "{out}");
    assert!(
        field(&f1, "description").starts_with(&format!("Drafted by Skuld: {s1}")),
        "{}",
        field(&f1, "description")
    );

    let b1 = builder();
    let (f2, s2) = file(&b1, "Fix x once more");
    let (rc, out) = review(
        &s2,
        &format!("### Amend {f1}: Fix x once more\n\nthe second sighting:\nexit 127 from kill\n"),
    );
    assert_eq!(rc, 0, "{out}");

    let (rc, row) = lc.run(&["show", &f2], None);
    let row: serde_json::Value =
        serde_json::from_str(&row).unwrap_or_else(|e| panic!("{rc} {e}: {row}"));
    assert_eq!(
        (
            row["bead"]["state"].as_str(),
            row["bead"]["reason"].as_str()
        ),
        (Some("SUPERSEDED"), Some(f1.as_str())),
        "{row}"
    );
    assert_eq!(field(&f2, "status"), "closed");
    let held = field(&f1, "notes");
    assert!(
        held.contains(&format!(
            "Amended by Skuld: {s2}, from {f2} filed by builder from {b1}"
        )) && held.contains("the second sighting:\nexit 127 from kill"),
        "{held}"
    );
    let told = field(&b1, "notes");
    assert!(
        told.contains(&format!("{f2} was folded into {f1} (\"Fix x\")")),
        "{told}"
    );
    assert!(
        state_of(&lc, &s2).contains("DONE"),
        "{}",
        state_of(&lc, &s2)
    );
    let waiting_now = || -> Vec<String> {
        let listed = ok(
            &[
                "work",
                "-",
                "open-items",
                "--repo",
                "spira",
                "--json",
                "--actor",
                "skuld",
            ],
            None,
        );
        let listed: Vec<serde_json::Value> = serde_json::from_str(&listed).unwrap();
        listed
            .iter()
            .filter_map(|w| w["id"].as_str().map(str::to_string))
            .collect()
    };
    let waiting = waiting_now();
    assert!(
        waiting.contains(&f1) && !waiting.contains(&f2),
        "{waiting:?}"
    );

    let blockers = |id: &str| -> Vec<String> {
        let (rc, out) = lc.run(&["show", id], None);
        assert_eq!(rc, 0, "{out}");
        let row: serde_json::Value = serde_json::from_str(&out).unwrap();
        row["bead"]["claim"]["blocks"]
            .as_array()
            .unwrap_or_else(|| panic!("no edges: {row}"))
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect()
    };
    // A pilgrim waits on its defect: folding the follow-up moves that wait to the survivor.
    let walk = builder();
    let out = ok(
        &[
            "work",
            &walk,
            "file-followup",
            "Fix x seen on a walk",
            "--for",
            "pilgrim",
            "--repo",
            "spira",
            "--body-file",
            "-",
            "--stdin",
            "## Build\nthe artifact, in spira-lc\n",
            "--actor",
            "pilgrim",
        ],
        None,
    );
    let defect = first_line(&out);
    let walked = out
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| panic!("no review filed: {out}"))
        .to_string();
    assert_eq!(blockers(&walk), std::slice::from_ref(&defect));
    // A pair holds one edge, so one the follow-up already has onto the survivor is in the way.
    ok(&["content", "dep", "add", &defect, &f1], None);
    let (rc, out) = review(
        &walked,
        &format!("### Amend {f1}: Fix x seen on a walk\n\nseen on a walk\n"),
    );
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        blockers(&walk),
        std::slice::from_ref(&f1),
        "{defect} was folded, and the walk still waits for the defect"
    );

    // An --after-landing follow-up has an order of its own, which the survivor would not keep.
    let b2 = builder();
    let out = ok(
        &[
            "work",
            &b2,
            "file-followup",
            "Fix x after mine",
            "--for",
            "builder",
            "--repo",
            "spira",
            "--after-landing",
            "--body-file",
            "-",
            "--stdin",
            "## Build\nthe artifact, in spira-lc\n",
            "--actor",
            "builder",
        ],
        None,
    );
    let later = first_line(&out);
    let ordered = out
        .lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or_else(|| panic!("no review filed: {out}"))
        .to_string();
    let (rc, out) = review(
        &ordered,
        &format!("### Amend {f1}: Fix x after mine\n\nafter mine\n"),
    );
    assert_ne!(rc, 0, "{out}");
    assert!(out.contains(&format!("{later} waits on {b2}")), "{out}");
    assert!(
        !field(&f1, "notes").contains("after mine"),
        "a refusal changes nothing"
    );

    // A half-applied fold: the row retired, the content write lost; and a whole one whose filer
    // was never told. The survivor has since been claimed.
    let half = [builder(), builder()].map(|bound| {
        let (followup, request) = file(&bound, &format!("Fix x for {bound}"));
        (bound, followup, request)
    });
    for (n, (_, followup, _)) in half.iter().enumerate() {
        let (rc, row) = lc.run(&["show", followup], None);
        let row: serde_json::Value =
            serde_json::from_str(&row).unwrap_or_else(|e| panic!("{rc} {e}: {row}"));
        let version = row["bead"]["version"].to_string().replace('"', "");
        ok(
            &[
                "event",
                "bead",
                followup,
                "--expect",
                "READY",
                "--version",
                &version,
                "--actor",
                "skuld",
                "--kind",
                &format!(r#"{{"Supersede":{{"by":"{f1}"}}}}"#),
            ],
            None,
        );
        if n == 1 {
            ok(&["bd-supersede", followup, &f1], None);
            assert_eq!(field(followup, "status"), "closed");
        }
    }
    claim(&f1, "builder");
    for (bound, followup, request) in &half {
        let (rc, out) = review(
            request,
            &format!("### Amend {f1}: Fix x for {bound}\n\nseen again from {bound}\n"),
        );
        assert_eq!(rc, 0, "{out}");
        assert_eq!(field(followup, "status"), "closed");
        assert!(
            field(&f1, "notes").contains(&format!("seen again from {bound}")),
            "{}",
            field(&f1, "notes")
        );
        assert!(
            field(bound, "notes").contains(&format!("{followup} was folded into {f1}")),
            "{}",
            field(bound, "notes")
        );
    }

    // A Concierge request reviews nothing: its amendment lands on the item and nothing is retired.
    let (f4, s4) = file(&b0, "Fix y");
    let (rc, out) = review(&s4, "### Draft: Fix y\n\n## Outcome\ny is fixed\n");
    assert_eq!(rc, 0, "{out}");
    let asked = first_line(&ok(
        &[
            "content",
            "create",
            "an intent about y",
            "--silent",
            "--labels",
            "repo:spira,draft",
        ],
        None,
    ));
    ok(&["create-bead", &asked, "--ready", "--repo", "spira"], None);
    let (rc, out) = review(
        &asked,
        &format!("### Amend {f4}: an intent about y\n\nthe Concierge's sighting\n"),
    );
    assert_eq!(rc, 0, "{out}");
    let held = field(&f4, "notes");
    assert!(
        held.contains(&format!(
            "Amended by Skuld: {asked}\n\nthe Concierge's sighting"
        )),
        "{held}"
    );
    assert!(state_of(&lc, &asked).contains("DONE"));

    let waiting = waiting_now();
    assert!(
        waiting.contains(&f4)
            && half
                .iter()
                .all(|(_, followup, _)| !waiting.contains(followup)),
        "{waiting:?}"
    );
}

const LONG_BODY_BYTES: usize = 17_000;

/// A body of exactly [`LONG_BODY_BYTES`] bytes ending `Depends: none`, with the characters a SQL
/// literal must escape.
fn long_body(mark: &str) -> String {
    const END: &str = "\nDepends: none";
    let mut body = format!("## Outcome\n{mark}\n");
    for n in 0.. {
        let line = format!("line {n}: it's a \\ \"quoted\" – value; %s\n");
        if body.len() + line.len() + END.len() > LONG_BODY_BYTES {
            break;
        }
        body.push_str(&line);
    }
    body.push_str(&"x".repeat(LONG_BODY_BYTES - body.len() - END.len()));
    body.push_str(END);
    body
}

fn long_draft(body: &str) -> String {
    format!("### Draft: T\n\n{body}\n\nOpen: x; default: y")
}

/// Writes `text` as a note and requires the request to read back as exactly `held`, from which
/// `body` files as draft `T`.
fn note_reads_back(lc: &Lc, request: &str, text: &str, held: &str, body: &str) {
    let (rc, out) = lc.settled(&["content", "note", request, "--stdin"], Some(text));
    assert_eq!(rc, 0, "{out}");
    let row = bead::parse_show_row(&lc.shows(request)).expect("content show --json is a row");
    assert!(
        row.notes == held,
        "the notes came back as {} bytes, wrote {}: {:?}",
        row.notes.len(),
        held.len(),
        row.notes.lines().zip(held.lines()).find(|(a, b)| a != b)
    );
    assert_eq!(
        bead::skuld_drafted(
            "T",
            body,
            "scribe-request",
            request,
            &row.labels,
            &row.notes
        ),
        Ok(())
    );
}

fn skuld_request(lc: &Lc) -> String {
    let (rc, out) = lc.settled(
        &[
            "content",
            "create",
            "review the follow-up",
            "--silent",
            "--labels",
            "scribe-request",
        ],
        None,
    );
    assert_eq!(rc, 0, "{out}");
    first_line(&out)
}

#[test_id(t51s16v)]
#[test]
fn a_17_kb_draft_note_reads_back_byte_for_byte_and_files() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc_with(&store, "long", &[("SPIRA_SKULD_LABEL", "scribe-request")]);
    let request = skuld_request(&lc);
    let body = long_body("first");
    assert_eq!(body.len(), LONG_BODY_BYTES);
    note_reads_back(&lc, &request, &long_draft(&body), &long_draft(&body), &body);
}

#[test_id(t0cr7b7)]
#[test]
fn a_17_kb_draft_note_over_a_prior_draft_reads_back_byte_for_byte_and_files() {
    let Some(store) = Store::up() else { return };
    let lc = writer_lc_with(&store, "prior", &[("SPIRA_SKULD_LABEL", "scribe-request")]);
    let request = skuld_request(&lc);
    let prior = "### Draft: P\n\nprior body\n\nOpen: z; default: w";
    let (rc, out) = lc.settled(&["content", "note", &request, "--stdin"], Some(prior));
    assert_eq!(rc, 0, "{out}");
    let body = long_body("first");
    note_reads_back(
        &lc,
        &request,
        &long_draft(&body),
        &format!("{prior}\n{}", long_draft(&body)),
        &body,
    );
    // A resend replaces only when the CASE matched the long value read: CONCAT would keep both.
    let again = long_body("second");
    note_reads_back(
        &lc,
        &request,
        &long_draft(&again),
        &format!("{prior}\n{}", long_draft(&again)),
        &again,
    );
}

// A real git repository is the fixture for what the service reads without starting git, so these
// tests start git to build it: the service must answer from the object files git wrote.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let git = tool("git").expect("git is on PATH or the harness tool path");
    let mut command = Command::new(git);
    command
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    if let Some(trace) = std::env::var_os("GIT_TRACE2_EVENT") {
        command.env("GIT_TRACE2_EVENT", trace);
    }
    let out = command
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "-c",
            "commit.gpgsign=false",
            // A detached maintenance run would repack beside the fixture's own gc.
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A checkout whose `local/main` holds one commit, and a branch per `(name, files)` that adds those files on top of it.
fn checkout_with_branches(dir: &Path, branches: &[(&str, &[&str])]) -> PathBuf {
    let root = dir.join("checkout");
    std::fs::create_dir_all(&root).unwrap();
    git_in(&root, &["init", "-q", "-b", "local/main"]);
    std::fs::write(root.join("README"), "base\n").unwrap();
    let big: String = (0..400)
        .map(|i| format!("line {i} of a file big enough that git packs its edits as deltas\n"))
        .collect();
    std::fs::write(root.join("big.txt"), big).unwrap();
    git_in(&root, &["add", "."]);
    git_in(&root, &["commit", "-q", "-m", "base"]);
    for (name, files) in branches {
        git_in(&root, &["checkout", "-q", "-b", name, "local/main"]);
        for file in *files {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            let edited = std::fs::read_to_string(root.join(file)).unwrap_or_default();
            std::fs::write(root.join(file), format!("{edited}{file}\n")).unwrap();
        }
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "work"]);
    }
    git_in(&root, &["checkout", "-q", "local/main"]);
    git_in(&root, &["gc", "-q"]);
    root
}

/// The commands a git trace says git started that are an automatic maintenance or gc run.
fn automatic_maintenance(trace: &str) -> Vec<String> {
    trace
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("a trace2 event"))
        .filter(|e| e["event"] == "child_start")
        .filter_map(|e| {
            let argv: Vec<&str> = e["argv"].as_array()?.iter().filter_map(|a| a.as_str()).collect();
            let has = |word| argv.contains(&word);
            (has("maintenance") && has("run") || has("gc") && has("--auto")).then(|| argv.join(" "))
        })
        .collect()
}

#[test_id(tepe2iy)]
#[test]
fn the_in_flight_fixture_repository_is_never_repacked_by_a_second_git_process() {
    let dir = testkit::TempDir::new("fixture-trace");
    let trace = dir.join("trace2.json");
    let _env = testkit::env(&[("GIT_TRACE2_EVENT", Some(trace.to_str().unwrap()))]);
    let root = checkout_with_branches(&dir, &[("spira/sp-a", &["a.rs", "big.txt"])]);
    let fixture = std::fs::read_to_string(&trace).unwrap();
    assert!(fixture.contains("child_start"), "git traced nothing: {fixture}");
    assert_eq!(automatic_maintenance(&fixture), Vec::<String>::new());

    // The matcher has to see a maintenance run for its silence above to mean anything.
    git_in(
        &root,
        &[
            "-c",
            "maintenance.auto=true",
            "-c",
            "maintenance.autoDetach=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "planted",
        ],
    );
    let planted = std::fs::read_to_string(&trace).unwrap();
    assert!(!automatic_maintenance(&planted).is_empty(), "{planted}");
}

/// A served lc whose `spira` repository is `checkout` (or names none), with one WORKING item per branch label.
fn serving_in_flight(
    store: &Store,
    name: &str,
    checkout: Option<&Path>,
    labels: &[&str],
) -> (Lc, Vec<String>) {
    serving_in_flight_based(store, name, checkout, "local/main", labels)
}

fn serving_in_flight_based(
    store: &Store,
    name: &str,
    checkout: Option<&Path>,
    base: &str,
    labels: &[&str],
) -> (Lc, Vec<String>) {
    let map = store.dir.join(format!("{name}.repos"));
    std::fs::write(
        &map,
        checkout
            .map(|c| format!("spira|{}|local|{base}||\n", c.display()))
            .unwrap_or_default(),
    )
    .unwrap();
    let lc = writer_lc_with(
        store,
        name,
        &[("SPIRA_REPO_MAP", &map.display().to_string())],
    );
    let ids = labels
        .iter()
        .map(|label| {
            // Seeded as rows: a content write's guard can be cut on a loaded host, and the write is not what these tests judge.
            let id = store.create_bead();
            store.sql(&format!(
                "INSERT INTO labels (issue_id, label) VALUES ('{id}', 'branch:{label}')"
            ));
            let (rc, out) = lc.run(&["create-bead", &id, "--ready", "--repo", "spira"], None);
            assert_eq!(rc, 0, "{out}");
            let claim =
                r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#;
            let (rc, out) = lc.run(
                &[
                    "event",
                    "bead",
                    &id,
                    "--expect",
                    "READY",
                    "--version",
                    "0",
                    "--actor",
                    "test",
                    "--kind",
                    claim,
                ],
                None,
            );
            assert_eq!(rc, 0, "claiming {id}: {out}");
            id
        })
        .collect();
    (lc, ids)
}

#[test_id(tmef335)]
#[test]
fn a_served_open_items_in_flight_lists_the_paths_a_branch_committed_in_plain_and_json() {
    let Some(store) = Store::up() else { return };
    let checkout = checkout_with_branches(&store.dir, &[("spira/sp-fixture", &["a.rs", "b/c.rs"])]);
    let (lc, ids) = serving_in_flight(&store, "if1", Some(&checkout), &["spira/sp-fixture"]);
    let (rc, plain) = lc.settled(
        &[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--in-flight",
            "--actor",
            "skuld",
        ],
        None,
    );
    assert_eq!(rc, 0, "{plain}");
    assert!(
        plain.contains("Changed on spira/sp-fixture: a.rs, b/c.rs"),
        "{plain}"
    );
    assert!(!plain.contains("cannot tell"), "{plain}");
    let (rc, json) = lc.settled(
        &[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--in-flight",
            "--json",
            "--actor",
            "skuld",
        ],
        None,
    );
    assert_eq!(rc, 0, "{json}");
    let rows: serde_json::Value =
        serde_json::from_str(&json).unwrap_or_else(|e| panic!("{e}: {json}"));
    assert_eq!(rows[0]["id"], ids[0].as_str());
    assert_eq!(rows[0]["changed"], serde_json::json!(["a.rs", "b/c.rs"]));
    assert_eq!(rows[0]["changed_total"], 2);
}

#[test_id(tcismp6)]
#[test]
fn a_served_row_whose_branch_does_not_resolve_says_so_and_the_other_row_still_lists_its_paths() {
    let Some(store) = Store::up() else { return };
    let checkout = checkout_with_branches(&store.dir, &[("spira/sp-real", &["x.rs", "big.txt"])]);
    let (lc, _) = serving_in_flight(
        &store,
        "if2",
        Some(&checkout),
        &["spira/sp-real", "spira/sp-missing"],
    );
    let (rc, plain) = lc.settled(
        &[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--in-flight",
            "--actor",
            "skuld",
        ],
        None,
    );
    assert_eq!(rc, 0, "{plain}");
    assert!(
        plain.contains("Changed on spira/sp-real: big.txt, x.rs"),
        "{plain}"
    );
    assert!(
        plain.contains("Changed: cannot tell: spira/sp-missing does not resolve to a commit"),
        "{plain}"
    );
    assert!(!plain.contains("starts no process"), "{plain}");
}

#[test_id(tqtq8nh)]
#[test]
fn a_served_open_items_in_flight_for_a_repository_with_no_checkout_fails_once_and_names_no_row() {
    let Some(store) = Store::up() else { return };
    let (lc, _) = serving_in_flight(&store, "if3", None, &["spira/sp-a", "spira/sp-b"]);
    let (rc, out) = lc.settled(
        &[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--in-flight",
            "--actor",
            "skuld",
        ],
        None,
    );
    assert_ne!(rc, 0, "{out}");
    assert_eq!(out.matches("spira has no checkout").count(), 1, "{out}");
    assert!(!out.contains("Changed"), "{out}");
}

#[test_id(tlsedtw)]
#[test]
fn a_served_open_items_in_flight_whose_landing_ref_does_not_resolve_fails_once_naming_it() {
    let Some(store) = Store::up() else { return };
    let checkout = checkout_with_branches(&store.dir, &[("spira/sp-a", &["a.rs"])]);
    let (lc, _) = serving_in_flight_based(
        &store,
        "if4",
        Some(&checkout),
        "local/gone",
        &["spira/sp-a", "spira/sp-b"],
    );
    let (rc, out) = lc.settled(
        &[
            "work",
            "-",
            "open-items",
            "--repo",
            "spira",
            "--in-flight",
            "--actor",
            "skuld",
        ],
        None,
    );
    assert_ne!(rc, 0, "{out}");
    assert_eq!(out.matches("local/gone").count(), 1, "{out}");
    assert!(!out.contains("Changed"), "{out}");
}

#[test_id(t8m1jrd)]
#[test]
fn the_stewards_verdict_on_a_built_screen_needs_its_captures_and_a_return_moves_the_item_to_rework()
{
    let Some(store) = Store::up() else { return };
    std::fs::remove_dir_all(store.dir.join("deck")).ok();
    let brief = "## Purpose\nuse the helper\n\n## Surfaces\n- Cards: at `/cards`, served by `web/cards.rs`; siblings: Decks\n- Decks: at `/decks`, served by `web/decks.rs`\n\n## Conventions\n- use the helper - example: `web/decks.rs`; code: `web/decks.rs`\n";
    let map = deck_map(&store, &[(".spira/product.md", brief)]);
    let root = store.dir.join("deck");
    let git = |args: &[&str]| testkit::git(&root, args).trim().to_string();
    let base = git(&["rev-parse", "HEAD"]);
    let lc = writer_lc_with(&store, "shots", &[("SPIRA_REPO_MAP", &map)]);
    let write = |args: &[&str]| {
        let (rc, out) = lc.settled(args, None);
        assert_eq!(rc, 0, "{args:?}: {out}");
        first_line(&out)
    };
    let create = |title: &str, labels: &str, body: &str| {
        write(&[
            "content", "create", title, "--silent", "--labels", labels, "-d", body,
        ])
    };
    let item = create("Draw", "repo:deck", "draw cards");
    git(&["checkout", "-q", "-b", &format!("spira/{item}")]);
    std::fs::create_dir_all(root.join("web")).unwrap();
    std::fs::write(root.join("web/cards.rs"), "fn draw_by_hand() {}\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "draw"]);
    let tip = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "main"]);
    write(&["create-bead", &item, "--ready", "--repo", "deck"]);
    for (expect, version, kind) in [
        (
            "READY",
            "0",
            r#"{"Claim":{"holder":"b-1","lease_until":4102444800,"persona":"builder"}}"#
                .to_string(),
        ),
        ("WORKING", "1", format!(r#"{{"Submit":{{"tip":"{tip}"}}}}"#)),
    ] {
        write(&[
            "event",
            "bead",
            &item,
            "--expect",
            expect,
            "--version",
            version,
            "--actor",
            "b-1",
            "--kind",
            &kind,
        ]);
    }
    let pass = create(
        "Steward pass",
        "steward,repo:deck",
        &format!("Item: {item}\nRepo: deck\nReady: 1\nTip: {tip}\nBase: {base}\n"),
    );
    let say = || {
        let argv = [
            "work",
            &pass,
            "verdict",
            "Draw",
            "return",
            "--quote",
            "draw_by_hand",
            "--stdin",
            "brief: \"use the helper\"",
            "--actor",
            "steward",
        ];
        let (rc, said) = lc.settled(&argv, None);
        lc.finished(rc, said)
    };
    let (rc, out) = say();
    assert_eq!(rc, 3, "{out}");
    assert!(out.contains("no capture of"), "{out}");

    let shots = spira_config::change_pass::shot_dir(&lc.dir.join("run"), &item, &tip);
    std::fs::create_dir_all(&shots).unwrap();
    std::fs::write(shots.join("look"), "Cards\nDecks\n").unwrap();
    let (rc, out) = say();
    assert_eq!(rc, 0, "{out}");
    assert!(state_of(&lc, &item).contains("REWORK"), "{out}");
    assert!(lc.shows(&item).contains("use the helper"));
    let (rc, facts) = lc.settled(&["fact", "list", "--ids", &item], None);
    assert!(
        rc == 0 && facts.contains(&format!("{tip} return")),
        "{facts}"
    );
}
