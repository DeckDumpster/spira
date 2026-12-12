//! `skuld-drafts` through the scheduler's own call path: the decider composed from its declaration,
//! the engine fetching what moved and the states from a served `spira-lc` store under the task's
//! name, a request's content answered by a double (the served fixture holds no content store),
//! and the conditions it holds published as `watch.publish`.
//!
//! The filing tests instead serve a real content store, with `spira-lc work-run` standing in for
//! the scheduler, so the decider's `work skuld-*` calls reach `bead.sh` as they do in service.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use decider::{Arg, Ask, Facts};
use deciders::skuld_drafts as sd;
use drafts::{draft_key, DraftMark};
use runtime::event::EventKind;
use runtime::facts::FactSource;
use runtime::journal::{Journal, StateRow, Turn};
use runtime::taskrig::TaskRig;
use runtime_host::facts::{store_call, StoreFacts, FETCH_BOUND, STORE_CALL};
use testkit::lc_store::LcStore;

use super::{reads_and_undeclared, registration};

const DECLARATION: &str = include_str!("../task.toml");
const STATE: &str = "skuld-drafts.state";
const CONFIG: &[(&str, &str)] = &[
    ("SPIRA_SKULD_LABEL", "skuld"),
    ("SPIRA_STEWARD_DEADLINE_SECS", "600"),
    ("SPIRA_SOURCE_CHECK_CATCHUP_MAX", "2"),
    ("SPIRA_SOURCE_CHECK_DEADLINE_SECS", "900"),
];

/// The store's facts, remembering the revision each read of what moved started from.
struct Recording {
    store: StoreFacts,
    since: Arc<Mutex<Vec<String>>>,
}

impl FactSource for Recording {
    fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
        for ask in asks {
            if let Ask::Read { argv, .. } = ask {
                if let Some(Arg::Text(from)) = argv
                    .iter()
                    .skip_while(|a| **a != Arg::text("--since"))
                    .nth(1)
                {
                    self.since.lock().unwrap().push(from.clone());
                }
            }
        }
        self.store.fetch(task, asks)
    }
}

fn registration_of() -> runtime::event::Registration {
    registration::<sd::Decide>(DECLARATION, CONFIG).1
}

/// What `content show` prints for a request with one draft, filed or not.
fn request(filed: bool) -> String {
    let notes = "### Draft: A\n\nthe text\n\n";
    let mut metadata = if filed {
        serde_json::json!({ draft_key(DraftMark::Filed, "A"): "sp-new" })
    } else {
        serde_json::json!({})
    };
    metadata["note_writers"] = format!("0:{}:session;", notes.len()).into();
    serde_json::json!([{"title": "Plan the work", "priority": 2, "labels": ["skuld"],
        "notes": notes, "metadata": metadata}])
    .to_string()
}

struct World {
    rig: TaskRig,
    stream: &'static str,
    tick: EventKind,
    since: Arc<Mutex<Vec<String>>>,
}

/// The row over `store`, a request's content being `shown`.
fn world(store: &LcStore, shown: String) -> World {
    let (_, stream, tick) = task_kernel::decide::boot(sd::NAME);
    let socket = store.socket().to_path_buf();
    let since = Arc::new(Mutex::new(vec![]));
    let rig = TaskRig::new(1, registration_of())
        .expect("the row boots")
        .with_facts(Arc::new(Recording {
            store: StoreFacts {
                lc_socket: socket.clone(),
                bound: FETCH_BOUND,
            },
            since: since.clone(),
        }))
        .double(STORE_CALL, move |input| {
            let argv = decider::store_argv(input).expect("a store call names its argv");
            match argv.first().map(String::as_str) {
                Some("content") => Ok(shown.clone()),
                Some("work") => Ok("sp-pass\n".into()),
                _ => runtime::ports::task_scope::as_task(sd::NAME, || {
                    store_call(&socket, FETCH_BOUND, input)
                }),
            }
        })
        .double("watch.publish", |_| Ok(String::new()));
    World {
        rig,
        stream,
        tick,
        since,
    }
}

impl World {
    /// The carry a predecessor journaled, as main stores it: a row for `through` and one for
    /// `watch`, handed to a runtime that restarts.
    fn resumed_from(&mut self, through: u64, watch: &str) {
        let row = |skey: &str, value: String| StateRow {
            task: sd::NAME.into(),
            skey: skey.into(),
            value,
            at: 0,
        };
        self.rig
            .journal
            .commit(&Turn {
                state: vec![row("through", through.to_string()), row("watch", watch.into())],
                tasks: [sd::NAME.to_string()].into(),
                ..Turn::default()
            })
            .expect("the carry is stored");
        self.rig
            .reopen(registration_of())
            .expect("the runtime restarts");
    }

    fn woken(&mut self) {
        self.rig
            .tick(self.stream, self.tick.clone())
            .expect("the turn reads the store");
        self.rig.advance(0).expect("the turns that follow run");
    }

    fn published(&self) -> Vec<serde_json::Value> {
        self.rig
            .requested()
            .iter()
            .filter(|q| q.name == "watch.publish")
            .map(|q| serde_json::from_str(&q.input).expect("a publish is json"))
            .collect()
    }

    fn shown(&self) -> Vec<Vec<String>> {
        self.rig
            .requested()
            .iter()
            .filter(|q| q.name == STORE_CALL)
            .filter_map(|q| decider::store_argv(&q.input))
            .filter(|argv| argv[0] == "content")
            .collect()
    }

    fn states(&self) -> usize {
        self.rig
            .journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .count()
    }

    /// The watch row the task last journaled.
    fn watch(&self) -> String {
        self.rig
            .journal
            .state_row(&(sd::NAME.to_string(), "watch".to_string()))
            .expect("the held conditions are journaled")
            .value
    }
}

fn without_source_check(tag: &str) -> LcStore {
    LcStore::serving_with(tag, &[("SPIRA_RUNES", r#"["builder","skuld"]"#)])
}

fn head(store: &LcStore) -> u64 {
    let seen: serde_json::Value =
        serde_json::from_str(&store.ok(&["event-seq", "--head"])).expect("event-seq is json");
    seen["seq"].as_u64().expect("event-seq names a seq")
}

fn done(store: &LcStore, id: &str) {
    store.ok(&[
        "event",
        "bead",
        id,
        "--expect",
        "READY",
        "--version",
        "0",
        "--actor",
        "t",
        "--kind",
        r#"{"Done":{"delivers":"the drafts"}}"#,
    ]);
}

#[test_id(tlkt6km)]
#[test]
fn a_done_request_with_an_unfiled_draft_is_held_on_its_topic_and_the_reads_are_the_tasks() {
    let store = without_source_check("skuld-drafts-held");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    let mut w = world(&store, request(false));
    w.resumed_from(carried, "{}");
    w.woken();
    assert_eq!(w.shown(), [["content", "show", "sp-r", "--json"].map(String::from)]);
    let published = w.published();
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0]["prefix"], "watch/skuld-drafts");
    assert!(
        published[0]["set"]["sp-r"]["text"]
            .as_str()
            .is_some_and(|t| t.contains("Plan the work") && t.contains("1 unfiled")),
        "{published:?}"
    );
    let (declared, _) = registration::<sd::Decide>(DECLARATION, CONFIG);
    let (read, undeclared) = reads_and_undeclared(&store, &declared);
    assert!(read.iter().any(|p| p == "lifecycle/"), "{read:?}");
    assert!(undeclared.is_empty(), "reads the declaration does not name: {undeclared:?}");
}

#[test_id(t7of61n)]
#[test]
fn a_request_whose_notes_predate_writer_records_has_its_drafts_listed_for_source_check() {
    let store = LcStore::serving_with(
        "skuld-drafts-predating",
        &[("SPIRA_RUNES", r#"["builder","skuld","source-check"]"#)],
    );
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    let mut book = drafts::notes::Notebook {
        notes: "### Draft: A\n\nthe text".into(),
        ..Default::default()
    };
    book.write("dwarf", "Released by dwarf: waits on its answer.");
    let shown = serde_json::json!([{"title": "Plan the work", "priority": 2,
        "labels": ["skuld", "repo:spira"], "notes": book.notes, "metadata": book.metadata}])
    .to_string();
    let mut w = world(&store, shown);
    w.resumed_from(carried, "{}");
    w.woken();
    let filed: Vec<String> = w
        .rig
        .requested()
        .iter()
        .filter_map(|q| decider::store_argv(&q.input))
        .filter(|argv| argv[0] == "work")
        .map(|argv| argv.join(" "))
        .collect();
    assert!(
        filed.iter().any(|a| a.contains("--for source-check")),
        "{filed:?} {:?}",
        w.published()
    );
}

#[test_id(tghrxae)]
#[test]
fn a_turn_that_moves_only_the_revision_journals_nothing_and_the_next_reads_from_it_and_a_changed_condition_journals(
) {
    let store = without_source_check("skuld-drafts-journal");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    store.ok(&["create-bead", "sp-q", "--repo", "spira", "--ready"]);
    let moved = head(&store);
    let mut w = world(&store, request(false));
    w.resumed_from(carried, "{}");
    w.woken();
    assert_eq!(w.states(), 0, "the look that only moved the revision journaled nothing");
    assert!(w.shown().is_empty() && w.published().is_empty());
    w.rig.boot_again().expect("the next turn runs");
    assert_eq!(
        w.since.lock().unwrap().last().map(String::as_str),
        Some(moved.to_string().as_str()),
        "the next look starts at the revision the quiet one moved to"
    );
    done(&store, "sp-r");
    w.rig.boot_again().expect("the next turn runs");
    w.rig.advance(0).expect("the look ends");
    assert_eq!(w.published().len(), 1);
    assert_eq!(w.states(), 1, "a look that changed what is held journaled it");
}

#[test_id(t4kj1v6)]
#[test]
fn a_carry_main_journaled_with_a_held_request_is_resumed_neither_dropping_nor_repeating_its_condition(
) {
    let store = without_source_check("skuld-drafts-resume");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    let carried = head(&store);
    done(&store, "sp-r");
    let mut first = world(&store, request(false));
    first.resumed_from(carried, "{}");
    first.woken();
    assert_eq!(first.published().len(), 1);
    let held = first.watch();
    let through = head(&store);
    let mut again = world(&store, request(false));
    again.resumed_from(through, &held);
    again.woken();
    assert!(again.published().is_empty(), "the held condition is not said again");
    assert_eq!(again.shown().len(), 1, "the held request is read though nothing moved for it");
    let mut filed = world(&store, request(true));
    filed.resumed_from(through, &held);
    filed.woken();
    let cleared = filed.published();
    assert_eq!(cleared.len(), 1, "{cleared:?}");
    assert_eq!(cleared[0]["clear"], serde_json::json!(["sp-r"]));
}

#[test_id(tpd48sa)]
#[test]
fn a_carry_with_no_revision_takes_the_head_as_its_baseline_and_holds_nothing_raised_before_it() {
    let store = without_source_check("skuld-drafts-baseline");
    store.ok(&["create-bead", "sp-r", "--repo", "spira", "--ready"]);
    done(&store, "sp-r");
    let mut w = world(&store, request(false));
    w.woken();
    assert!(w.shown().is_empty() && w.published().is_empty());
    let carry: sd::Carry = serde_json::from_str(
        &w.rig
            .journaled()
            .into_iter()
            .rfind(|e| e.kind.tag == STATE)
            .expect("the baseline is journaled")
            .kind
            .body,
    )
    .expect("the carry parses");
    assert_eq!(carry.through, Some(head(&store)));
}

const FILING_ROSTER: &str = r#"["builder","skuld","source-check"]"#;

/// A product repository, a content store on a private dolt, a control store, `spira-lc serve`
/// over both and `spira-lc work-run` running what it records.
struct Filer {
    dir: testkit::TempDir,
    toml: PathBuf,
    socket: PathBuf,
    fixture: String,
    children: Vec<Child>,
}

fn harness() -> PathBuf {
    spira_config::resolve::locate_home_for_process().expect("run under `work test`")
}

fn dolt() -> String {
    let declared = spira_config::process::cfg("SPIRA_PATH").unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_default();
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::var("TESTDB_DOLT")
        .ok()
        .filter(|d| !d.is_empty())
        .or_else(|| {
            format!("{path}:{declared}:{home}/spira-env/bin")
                .split(':')
                .map(|d| Path::new(d).join("dolt"))
                .find(|p| p.is_file())
                .map(|p| p.display().to_string())
        })
        .expect("no dolt on PATH, spira.path or ~/spira-env/bin")
}

impl Filer {
    fn new(tag: &str) -> Filer {
        let dir = testkit::TempDir::new(tag);
        let schema = testkit::manifest_dir().join("../spira-lc/beads-schema.sql");
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let out = Command::new(testkit::bin_exe("testenv"))
            .args(["testdb", "up", "--tag", "skuld-drafts", "--dolt", &dolt()])
            .arg("--schema")
            .arg(schema)
            .arg("--root")
            .arg(dir.join("db"))
            .output()
            .expect("testenv runs");
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "testdb up: {said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value = |key: &str| {
            said.lines()
                .find_map(|l| l.strip_prefix(&format!("{key}=")))
                .unwrap_or_default()
                .to_string()
        };
        for sub in ["run", "home", "release/bin", "repo"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        std::os::unix::fs::symlink(harness(), dir.join("release/spira")).unwrap();
        for bin in ["bead", "spira-lc", "spira-config"] {
            std::os::unix::fs::symlink(testkit::bin_exe(bin), dir.join("release/bin").join(bin))
                .unwrap();
        }
        let repo = dir.join("repo").display().to_string();
        std::fs::write(
            dir.join("repos"),
            format!("demo|{repo}|push|local/main||true|self\n"),
        )
        .unwrap();
        std::fs::write(
            dir.join("guards"),
            "law-fixture | refuse | forbidden phrase\n",
        )
        .unwrap();
        let socket = dir.join("lc.sock");
        let scheduler = dir.join("scheduler.sock");
        let listener = std::os::unix::net::UnixListener::bind(&scheduler).expect("a socket");
        std::thread::spawn(move || {
            runtime::socket::answer(&listener, &|_| Ok(r#"{"halted":false,"tasks":[]}"#.into()))
        });
        let path = |p: &str| dir.join(p).display().to_string();
        let declared = [
            ("SPIRA_DB", value("TESTDB_DIR")),
            ("SPIRA_BEADS_SQL_HOST", "127.0.0.1".into()),
            ("SPIRA_BEADS_SQL_PORT", value("TESTDB_SERVER_PORT")),
            ("SPIRA_BEADS_SQL_USER", "spira_lc_ro".into()),
            ("SPIRA_BEADS_SQL_PASSWORD_FILE", path("reader.credential")),
            ("SPIRA_BEADS_SQL_WRITER_PASSWORD_FILE", path("writer.credential")),
            ("SPIRA_RUNES", FILING_ROSTER.into()),
            ("SPIRA_SKULD_LABEL", "skuld".into()),
            ("SPIRA_RUNES_DIR", harness().join("runes").display().to_string()),
            ("SPIRA_STATUTE_GUARDS", path("guards")),
            ("SPIRA_WORKSPACES", dir.path().display().to_string()),
            ("SPIRA_RUN", path("run")),
            ("SPIRA_LC_STORE_PATH", path("control.db")),
            ("SPIRA_LC_SOCKET", socket.display().to_string()),
            ("SPIRA_RUNTIME_SOCKET", scheduler.display().to_string()),
            ("SPIRA_REPO_MAP", path("repos")),
            ("SPIRA_HOME_REPO", "elsewhere".into()),
            ("SPIRA_OPERATOR_ACTOR", "pat".into()),
            ("SPIRA_VICTORIALOGS_URL", "http://127.0.0.1:9".into()),
        ];
        let all: Vec<(&str, &str)> = declared.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let toml = spira_config::process::fixture_toml(dir.path(), &all);
        let mut filer = Filer {
            toml,
            socket,
            fixture: value("TESTDB_FIXTURE"),
            children: vec![],
            dir,
        };
        for verb in [
            "admin-create-store",
            "admin-provision-reader",
            "admin-provision-writer",
        ] {
            filer.ok(&[verb]);
        }
        filer.start("serve", Some(" ready after "));
        filer.start("work-run", None);
        filer
    }

    /// Starts `spira-lc <verb>`, returning once its stderr holds `ready`.
    fn start(&mut self, verb: &str, ready: Option<&str>) {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let mut child = self
            .command(&testkit::bin_exe("spira-lc"))
            .arg(verb)
            .stderr(Stdio::piped())
            .spawn()
            .expect("spira-lc runs");
        let mut stderr = std::io::BufReader::new(child.stderr.take().unwrap());
        let (mut said, mut line) = (String::new(), String::new());
        while let Some(ready) = ready.filter(|r| !line.contains(r)) {
            line.clear();
            assert!(
                stderr.read_line(&mut line).expect("stderr reads") > 0,
                "{verb} ended before it said {ready:?}: {said}"
            );
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut stderr, &mut std::io::stderr()));
        self.children.push(child);
    }

    fn command(&self, program: &Path) -> Command {
        let mut c = Command::new(program);
        let bins = testkit::bin_exe("bead");
        c.env_clear()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    bins.parent().expect("a bin dir").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("SPIRA_TOML", &self.toml)
            .env("SPIRA_HOME", harness())
            .env("SPIRA_RELEASE", self.dir.join("release"))
            .env("SPIRA_REPO_MAP", self.dir.join("repos"))
            .env("SPIRA_LC_BIN", testkit::bin_exe("spira-lc"))
            .env("BEAD_CONTRACT_CONSIDERED", "a fixture repository")
            .env("HOME", self.dir.join("home"))
            .env("TMPDIR", self.dir.path());
        c
    }

    fn ok(&self, args: &[&str]) -> String {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let out = self
            .command(&testkit::bin_exe("spira-lc"))
            .args(args)
            .output()
            .expect("spira-lc runs");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "{args:?}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    fn create(&self, title: &str, labels: &str, priority: &str) -> String {
        let out = self.ok(&[
            "content", "create", title, "--silent", "-l", labels, "-p", priority, "-d",
            "## Build\nthe old thing",
        ]);
        out.lines().last().expect("an id").trim().to_string()
    }

    fn row(&self, id: &str) -> serde_json::Value {
        let out = self.ok(&["show", id]);
        serde_json::Deserializer::from_str(&out)
            .into_iter::<serde_json::Value>()
            .next()
            .unwrap()
            .unwrap()["bead"]
            .clone()
    }

    fn express(&self, id: &str) -> bool {
        matches!(
            self.row(id)["express"].as_str(),
            Some("1" | "true")
        )
    }

    fn event(&self, id: &str, kind: &str) {
        let row = self.row(id);
        self.ok(&[
            "event",
            "bead",
            id,
            "--expect",
            row["state"].as_str().expect("a state"),
            "--version",
            row["version"].as_str().unwrap_or(&row["version"].to_string()),
            "--actor",
            "t",
            "--kind",
            kind,
        ]);
    }

    fn issue(&self, id: &str) -> serde_json::Value {
        let out = self.ok(&["content", "show", id, "--json"]);
        serde_json::from_str::<serde_json::Value>(&out).unwrap()[0].clone()
    }

    /// A DONE Skuld request whose `notes` its session wrote, the source check matching them.
    /// The revision the decider has read to is taken before it ends.
    fn request(&self, notes: &[&str], express: bool) -> (String, u64) {
        let id = self.create("Plan the work", "repo:demo,skuld", "1");
        self.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
        for note in notes {
            self.ok(&["work", &id, "note", note, "--writer", "session"]);
        }
        if express {
            self.ok(&["express", &id]);
        }
        self.judge(&id);
        let carried = head_of(&self.ok(&["event-seq", "--head"]));
        self.event(&id, r#"{"Done":{"delivers":"the drafts"}}"#);
        (id, carried)
    }

    fn judge(&self, request: &str) {
        let shown = self.issue(request);
        let metadata = shown["metadata"].as_object().cloned().unwrap_or_default();
        let session = drafts::Session::read(shown["notes"].as_str().unwrap(), &metadata)
            .expect("the notes read");
        let record = drafts::source_check::Record {
            call: drafts::source_check::Call::Match,
            judged: drafts::source_check::judgeable(&session, &metadata),
            ledger: serde_json::json!({}),
        };
        let pair = format!("{}={}", record.key(), record.encode());
        self.ok(&["content", "update", request, "--set-metadata", &pair]);
    }

    /// The items filed from a request, by title.
    fn items(&self) -> Vec<serde_json::Value> {
        let out = self.ok(&[
            "content", "list", "--label", "plan", "--all", "--limit", "0", "--json",
        ]);
        serde_json::from_str(&out[out.find('[').expect("a list")..]).expect("a json list")
    }

    fn filed_as(&self, request: &str, title: &str) -> String {
        let key = draft_key(DraftMark::Filed, title);
        self.issue(request)["metadata"][&key]
            .as_str()
            .unwrap_or_else(|| panic!("{title} is not recorded as filed"))
            .to_string()
    }
}

impl Drop for Filer {
    fn drop(&mut self) {
        for child in self.children.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let _ = Command::new(testkit::bin_exe("testenv"))
            .args(["testdb", "down", "--fixture", &self.fixture])
            .output();
    }
}

fn head_of(printed: &str) -> u64 {
    let seen: serde_json::Value = serde_json::from_str(printed).expect("event-seq is json");
    seen["seq"].as_u64().expect("event-seq names a seq")
}

/// The row over the filing world. While `lose` is set, a filing is made and its answer lost.
struct Filing {
    w: World,
    called: Arc<Mutex<Vec<Vec<String>>>>,
    lose: Arc<AtomicBool>,
}

fn filing_world(filer: &Filer, carried: u64) -> Filing {
    let (_, stream, tick) = task_kernel::decide::boot(sd::NAME);
    let socket = filer.socket.clone();
    let called = Arc::new(Mutex::new(vec![]));
    let lose = Arc::new(AtomicBool::new(false));
    let (calls, lost) = (called.clone(), lose.clone());
    let rig = TaskRig::new(1, registration_of())
        .expect("the row boots")
        .with_facts(Arc::new(StoreFacts {
            lc_socket: socket.clone(),
            bound: FETCH_BOUND,
        }))
        .double(STORE_CALL, move |input| {
            let argv = decider::store_argv(input).expect("a store call names its argv");
            let filing = argv.first().is_some_and(|a| a == "work");
            if filing {
                calls.lock().unwrap().push(argv);
            }
            let answer = runtime::ports::task_scope::as_task(sd::NAME, || {
                store_call(&socket, FETCH_BOUND, input)
            });
            match filing && lost.load(Ordering::SeqCst) {
                true => Err("the answer was lost".into()),
                false => answer,
            }
        })
        .double("watch.publish", |_| Ok(String::new()));
    let mut w = World {
        rig,
        stream,
        tick,
        since: Arc::default(),
    };
    w.resumed_from(carried, "{}");
    Filing { w, called, lose }
}

impl Filing {
    fn again(&mut self) {
        self.w.rig.boot_again().expect("the next turn runs");
        self.w.rig.advance(0).expect("the look ends");
    }

    fn filings(&self) -> usize {
        self.called.lock().unwrap().len()
    }

    /// The lines published once, to `watch/skuld-drafts/event`.
    fn said(&self) -> Vec<String> {
        self.w
            .published()
            .iter()
            .filter_map(|p| p["event"]["text"].as_str().map(str::to_string))
            .collect()
    }

    /// The line held for `request`, as last published; `None` once cleared or never held.
    fn line(&self, request: &str) -> Option<String> {
        self.w.published().iter().fold(None, |held, p| {
            if p["clear"].as_array().is_some_and(|c| c.iter().any(|i| i == request)) {
                None
            } else {
                p["set"][request]["text"]
                    .as_str()
                    .map(str::to_string)
                    .or(held)
            }
        })
    }
}

const ONE: &str = "### Draft: One\n\n## Build\nthe first thing\nDepends: none";
const BY_HAND: &str = "### Draft: By hand\n\n## Build\nthe third thing\nDepends: none";
const TWO: &str = "### Draft: Two\n\n## Build\nthe second thing\nDepends: draft 1";

fn blocks(issue: &serde_json::Value) -> Vec<String> {
    issue["dependencies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["type"] == "blocks")
        .filter_map(|d| d["depends_on_id"].as_str().map(str::to_string))
        .collect()
}

#[test_id(tpkr5sa)]
#[test]
fn a_matched_requests_drafts_are_filed_in_order_with_their_edges_and_said_in_one_line() {
    let filer = Filer::new("skuld-drafts-filed");
    let (request, carried) = filer.request(&[ONE, TWO], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let (one, two) = (filer.filed_as(&request, "One"), filer.filed_as(&request, "Two"));
    for id in [&one, &two] {
        let issue = filer.issue(id);
        assert_eq!(issue["priority"], 1, "{issue}");
        assert_eq!(issue["metadata"]["drafted_by"], request.as_str(), "{issue}");
        let labels = issue["labels"].to_string();
        assert!(labels.contains("plan") && labels.contains("repo:demo"), "{labels}");
        assert!(!filer.express(id));
    }
    assert_eq!(blocks(&filer.issue(&two)), std::slice::from_ref(&one));
    assert!(blocks(&filer.issue(&one)).is_empty());
    assert_eq!(filer.items().len(), 2);
    let said = f.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].contains(&request)
            && said[0].contains(&format!("{one} \"One\""))
            && said[0].contains(&format!("{two} \"Two\"")),
        "{said:?}"
    );
    assert_eq!(f.line(&request), None);
}

#[test_id(tvpn9jr)]
#[test]
fn an_express_requests_items_are_filed_express() {
    let filer = Filer::new("skuld-drafts-express");
    let (request, carried) = filer.request(&[ONE, TWO], true);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    for title in ["One", "Two"] {
        let id = filer.filed_as(&request, title);
        assert!(filer.express(&id), "{title}");
    }
}

#[test_id(tpowj97)]
#[test]
fn a_replacement_is_applied_while_its_item_waits_and_named_while_a_builder_holds_it() {
    let filer = Filer::new("skuld-drafts-replace");
    let item = |title: &str| {
        let id = filer.create(title, "repo:demo,plan,spira", "2");
        filer.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
        id
    };
    let (ready, held) = (item("Ready one"), item("Held one"));
    filer.event(
        &held,
        r#"{"Claim":{"holder":"dwarf-1","lease_until":4102444800,"persona":"builder"}}"#,
    );
    let notes = [
        format!("### Replace {ready}: Ready one\n\n## Build\nthe new ready body"),
        format!("### Replace {held}: Held one\n\n## Build\nthe new held body"),
    ];
    let (request, carried) = filer.request(&[&notes[0], &notes[1]], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let body = |id: &str| filer.issue(id)["description"].as_str().unwrap_or("").to_string();
    assert!(body(&ready).contains("the new ready body"), "{}", body(&ready));
    assert!(!body(&held).contains("the new held body"));
    let said = f.said();
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains(&ready) && !said[0].contains(&held), "{said:?}");
    let line = f.line(&request).expect("the held replacement keeps the request held");
    assert!(line.contains(&held) && line.contains("waits"), "{line}");
    filer.event(&held, r#""Release""#);
    f.again();
    assert!(body(&held).contains("the new held body"), "{}", body(&held));
    assert_eq!(f.said().len(), 2, "{:?}", f.said());
    assert_eq!(f.line(&request), None);
}

#[test_id(tj1oufm)]
#[test]
fn a_refused_draft_is_named_holds_back_what_waits_on_it_and_is_not_tried_again() {
    let filer = Filer::new("skuld-drafts-refused");
    let bad = "### Draft: One\n\n## Build\nthe first thing\nDepends: sp-nothere";
    let (request, carried) = filer.request(&[bad, TWO], false);
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    let line = f.line(&request).expect("held");
    assert!(
        line.contains("\"One\" was refused: bead: --depends-on sp-nothere: no such bead")
            && line.contains("held back behind it: \"Two\""),
        "{line}"
    );
    assert!(filer.items().is_empty());
    assert_eq!(f.filings(), 1);
    filer.ok(&["create-bead", "sp-other", "--repo", "demo", "--ready"]);
    f.again();
    assert_eq!(f.filings(), 1, "the request is unchanged");
    let again = "### Draft: One\n\n## Build\nthe first thing\nDepends: none";
    filer.ok(&["work", &request, "note", again, "--writer", "session"]);
    filer.judge(&request);
    f.again();
    assert_eq!(filer.items().len(), 2);
    assert_eq!(f.line(&request), None);
}

#[test_id(t1rbldf)]
#[test]
fn a_draft_already_filed_is_not_filed_again_after_a_lost_answer_or_a_filing_by_hand() {
    let filer = Filer::new("skuld-drafts-once");
    let (_, carried) = filer.request(&[ONE, TWO], false);
    let mut first = filing_world(&filer, carried);
    first.lose.store(true, Ordering::SeqCst);
    first.w.woken();
    assert_eq!(filer.items().len(), 1, "the first filing was made");
    let mut resumed = filing_world(&filer, carried);
    resumed.w.woken();
    assert_eq!(filer.items().len(), 2);
    resumed.again();
    assert_eq!(filer.items().len(), 2);

    let (hand, carried) = filer.request(&[BY_HAND], false);
    #[allow(
        clippy::disallowed_methods,
        reason = "test scaffolding: no scheduler task starts it"
    )]
    let out = filer
        .command(&filer.dir.join("release/spira/bead.sh"))
        .env("SPIRA_CONCIERGE", "1")
        .args(["file", "By hand", "--for", "builder", "--repo", "demo"])
        .args(["--priority", "1", "--drafted-by", &hand])
        .output()
        .expect("bead.sh runs");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let mut f = filing_world(&filer, carried);
    f.w.woken();
    assert_eq!(filer.items().len(), 3);
    assert_eq!(f.filings(), 0);
}
