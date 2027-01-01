//! A move between two directories standing for two machines: a `file://` backup, real git
//! repositories, and stand-ins for the programs that need a served installation.

#[macro_use]
extern crate spira_test_id;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use relocate::arrive::{arrive, mangle, Arrive, Report};
use relocate::carry::Source;
use relocate::handover::handover;
use relocate::host::{Host, Live, Ran};
use relocate::{config, ship};
use spira_config::writers::{self, Writer};
use spira_config::{carried_stops, scoped_stop};
use state_store_sqlite::durability::put::{Dest, Uploader};
use state_store_sqlite::durability::revlog::{run_name, snapshot_name};
use testkit::{git_at, TempDir};

const SESSION: &str = "11111111-2222-4333-8444-555555555555";

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every file under `dir` with its contents, `.git` aside.
fn everything(dir: &Path, into: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for e in fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            if e.file_name() != ".git" {
                everything(&p, into);
            }
        } else {
            into.insert(p.clone(), fs::read(&p).unwrap());
        }
    }
}

/// A complete config with `edit` laid over it.
fn config_file(to: &Path, edit: &[(&str, &str)]) {
    let complete = testkit::manifest_dir().join("../spira/testlib/complete.toml");
    let mut doc: toml::Table = toml::from_str(&read(&complete)).unwrap();
    for (path, value) in edit {
        let parts: Vec<&str> = path.split('.').collect();
        let (leaf, parents) = parts.split_last().unwrap();
        let mut at = &mut doc;
        for p in parents {
            at = at
                .entry(p.to_string())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()))
                .as_table_mut()
                .unwrap();
        }
        at.insert(leaf.to_string(), (*value).into());
    }
    write(to, &toml::to_string(&doc).unwrap());
}

struct World {
    dir: TempDir,
    token: String,
}

impl World {
    fn old(&self) -> PathBuf {
        self.dir.path().join("old")
    }
    fn new_home(&self) -> PathBuf {
        self.dir.path().join("new")
    }
    fn backup(&self) -> PathBuf {
        self.dir.path().join("backup")
    }
    fn toml(&self, home: &Path) -> PathBuf {
        home.join("cfg/config.toml")
    }

    fn settings(home: &Path, model: &str, agent: &str) -> Vec<(String, String)> {
        let h = home.display().to_string();
        [
            ("spira.run", format!("{h}/run")),
            ("spira.db", format!("{h}/db")),
            ("spira.dolt_data", format!("{h}/dolt")),
            ("spira.releases", format!("{h}/releases")),
            ("spira.lc_store_path", format!("{h}/run/lc-control.db")),
            ("spira.lc_ship_dir", String::new()),
            (
                "spira.memories_cache",
                format!("{h}/run/memories-cache.json"),
            ),
            ("spira.mail", format!("{h}/run/mail")),
            ("spira.token_projects", format!("{h}/.claude/projects")),
            ("spira.wiki", format!("{h}/brain")),
            ("spira.repo_map", format!("{h}/cfg/repos")),
            ("spira.test_registry_path", String::new()),
            ("spira.lc_backup_db", "spira".into()),
            ("spira.lc_backup_sync_dir", String::new()),
            ("spira.dolt_unit", "dolt-beads.service".into()),
            ("spira.agent", agent.into()),
            ("persona.concierge.model", model.into()),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .to_vec()
    }

    fn configure(&self, home: &Path, model: &str, agent: &str, more: &[(&str, &str)]) {
        let base = Self::settings(home, model, agent);
        let mut edit: Vec<(&str, &str)> =
            base.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        edit.extend_from_slice(more);
        config_file(&self.toml(home), &edit);
    }

    fn make() -> World {
        let w = World {
            dir: TempDir::new("relocate"),
            token: ["ghp", "0123456789012345678901234567"].join("_"),
        };
        let old = w.old();
        let remote = w.dir.path().join("alpha.git");
        fs::create_dir_all(&remote).unwrap();
        git_at(&remote, 1, &["init", "-q", "--bare", "-b", "main"]);
        let checkout = old.join("repos/alpha");
        fs::create_dir_all(&checkout).unwrap();
        git_at(&checkout, 1, &["init", "-q", "-b", "main"]);
        write(&checkout.join("spira/testenv/Containerfile"), "FROM x\n");
        git_at(&checkout, 1, &["add", "."]);
        git_at(&checkout, 1, &["commit", "-qm", "one"]);
        let url = remote.display().to_string();
        git_at(&checkout, 1, &["remote", "add", "origin", &url]);
        git_at(&checkout, 1, &["push", "-q", "origin", "main"]);
        git_at(&checkout, 1, &["branch", "local/main", "main"]);

        write(&old.join("claude"), "the real agent");
        write(&old.join("brain/index.md"), "wiki");
        write(&old.join("run/cr/001/page.md"), "review one");
        fs::create_dir_all(old.join("run/cr/012")).unwrap();
        write(&old.join("run/mail/operator/new/1"), "a message");
        write(
            &old.join("run/concierge-session"),
            &format!("{SESSION}\n{}\n", old.join("brain").display()),
        );
        let folder = mangle(&old.join("brain").display().to_string());
        write(
            &old.join(format!(".claude/projects/{folder}/{SESSION}.jsonl")),
            "{\"said\":1}\n",
        );
        let key = old.join("app.pem");
        write(&key, "-----BEGIN PRIVATE KEY-----\n");
        let (checkout, key, token) = (
            checkout.display().to_string(),
            key.display().to_string(),
            w.token.clone(),
        );
        let agent = old.join("claude").display().to_string();
        w.configure(
            &old,
            "newest-model",
            &agent,
            &[
                ("repo.alpha.path", &checkout),
                ("repo.alpha.mode", "queue.local"),
                ("repo.alpha.base", "local/main"),
                ("spira.gh_app_key", &key),
                ("spira.broker_gh_token", &token),
            ],
        );
        w
    }

    /// The old machine's upload of the five things.
    fn ship(&self, now: u64) -> String {
        self.ship_from(&self.old(), &self.backup(), now)
    }

    fn ship_from(&self, home: &Path, backup: &Path, now: u64) -> String {
        let doc = config::load(&self.toml(home)).unwrap();
        let up = Uploader {
            dest: Dest::File(backup.to_path_buf()),
            creds: None,
            deadline: Duration::from_secs(60),
        };
        let source = Source {
            doc: &doc,
            host: &Live,
        };
        let state = home
            .join("run/carried-ship")
            .join(backup.file_name().unwrap());
        ship::ship(&source, &home.display().to_string(), &up, &state, now).unwrap()
    }

    /// What lc-serve and lc-backup had put there: two snapshots, runs, a database, the registry.
    fn stores(&self) {
        let off = self.backup();
        for rev in [3, 9] {
            write(
                &off.join("hourly/snapshot").join(snapshot_name(rev)),
                "snap",
            );
            write(
                &off.join("hourly-chain/sum").join(snapshot_name(rev)),
                "sum",
            );
        }
        write(
            &off.join("hourly-chain/revlog").join(run_name(4, 9)),
            "old run",
        );
        write(
            &off.join("hourly-chain/revlog").join(run_name(10, 11)),
            "run",
        );
        write(
            &off.join("spira/manifests/20260101-h1"),
            "5:__DOLT__:l:r:g:aaaa:1",
        );
        write(
            &off.join("spira/manifests/20260102-h2"),
            "5:__DOLT__:l:r:g:bbbb:1",
        );
        write(&off.join("spira/files/aaaa"), "older table");
        write(&off.join("spira/files/bbbb"), "newest table");
        write(&off.join("archive/test-registry-1.sqlite"), "registry");
    }

    /// The new machine just after its release was installed: its own answers, and units.
    fn install_new(&self) {
        let new = self.new_home();
        let toml = self.toml(&new);
        let stand_in = new.join("stand-in").display().to_string();
        self.configure(
            &new,
            "shipped-model",
            &stand_in,
            &[
                ("spira.wiki", ""),
                ("spira.gh_app_key", ""),
                ("spira.broker_gh_token", ""),
            ],
        );
        let answered: Vec<(&str, Writer)> = [
            "spira.run",
            "spira.db",
            "spira.dolt_data",
            "spira.releases",
            "spira.agent",
        ]
        .map(|k| (k, Writer::Install))
        .to_vec();
        writers::record(&toml, &read(&toml), &answered).unwrap();
        self.release_into(&new);
        write(&new.join("run/lc-control.db"), "the fresh store");
        write(&new.join("run/statutes/s"), "shipped");
        write(&new.join("dolt/spira/.dolt/fresh"), "fresh");
        write(
            &new.join("db/.beads/metadata.json"),
            "{\"dolt_database\":\"sp\"}",
        );
    }

    /// An installed release's tools and units under `home`.
    fn release_into(&self, home: &Path) {
        let release = home.join("releases/current");
        for tool in [
            "bin/spira-lc",
            "bin/spira-install",
            "bin/world",
            "bin/doctor",
            "bin/testenv",
            "spira/lc-backup.sh",
        ] {
            fs::create_dir_all(release.join(tool).parent().unwrap()).unwrap();
            testkit::write_exe(release.join(tool), "#!/bin/sh\n");
        }
        write(
            &release.join("systemd/lc-backup.service"),
            "EnvironmentFile=-%h/.config/lc-backup.env\n",
        );
        for unit in [
            "lc-serve.service",
            "spira-runtime-prod.service",
            "spira-x.timer",
            "spira-x.service",
        ] {
            write(
                &home.join("units").join(unit),
                &format!("x {}\n", release.display()),
            );
        }
        write(&home.join("units/dolt-beads.service"), "dolt sql-server\n");
        write(&home.join("units/other.service"), "not ours\n");
    }

    fn arrive(&self, host: &Stand, to: &str) -> Result<Report, String> {
        let from = format!("file://{}", self.backup().display());
        self.arrive_on(&self.new_home(), host, &from, to)
    }

    fn arrive_on(&self, new: &Path, host: &Stand, from: &str, to: &str) -> Result<Report, String> {
        arrive(&Arrive {
            host,
            toml: self.toml(new),
            from: from.to_string(),
            to: to.to_string(),
            home: new.display().to_string(),
            unit_dir: new.join("units"),
            runtime_dir: new.join("xdg"),
            supervisor: vec!["supervise".into()],
            release: new.join("releases/current"),
        })
    }

    fn to(&self) -> String {
        format!("file://{}", self.dir.path().join("new-backup").display())
    }
}

/// The contents of the last file by name in `dir`.
fn newest(dir: &Path) -> Option<String> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    fs::read_to_string(files.pop()?).ok()
}

#[derive(Default)]
struct Stand {
    /// The machine the commands run on; its store files are what they read.
    home: PathBuf,
    holds_lease: Cell<bool>,
    unshipped: Cell<bool>,
    /// Commands starting with this fail every time.
    down: Cell<Option<&'static str>>,
    lease_unanswered: Cell<bool>,
    install_writes: Cell<bool>,
    /// A planning write made while the projects are connected.
    meanwhile: Cell<bool>,
    ran: RefCell<Vec<String>>,
    /// The first command starting with this fails once.
    fails: RefCell<Option<&'static str>>,
}

impl Stand {
    fn count(&self, start: &str) -> usize {
        self.ran
            .borrow()
            .iter()
            .filter(|c| c.starts_with(start))
            .count()
    }
}

impl Host for Stand {
    fn run(&self, argv: &[&str], cwd: Option<&Path>, secs: u64) -> Ran {
        // A release's tool is run by its path; it is told apart by its name.
        let name = Path::new(argv[0]).file_name().unwrap().to_str().unwrap();
        let line = [&[name], &argv[1..]].concat().join(" ");
        self.ran.borrow_mut().push(line.clone());
        let planning = self.home.join("dolt/spira/.dolt/loaded");
        if name == "spira-install" && self.install_writes.get() {
            write(&planning, "planning installed");
        }
        if name == "git" && self.meanwhile.replace(false) {
            write(&planning, "planning meanwhile");
        }
        let failing = self.fails.borrow().is_some_and(|f| line.starts_with(f));
        if failing || self.down.get().is_some_and(|d| line.starts_with(d)) {
            if failing {
                self.fails.borrow_mut().take();
            }
            return Ran {
                code: 1,
                err: "stopped here".into(),
                ..Ran::default()
            };
        }
        let after = |flag: &str| {
            let at = argv.iter().position(|a| *a == flag).unwrap();
            PathBuf::from(argv[at + 1])
        };
        let mut ran = Ran::default();
        match (name, argv.get(1).copied()) {
            ("git" | "mv", _) => return Live.run(argv, cwd, secs),
            ("spira-lc", Some("list")) => {
                let store = fs::read_to_string(self.home.join("run/lc-control.db"));
                ran.out = store
                    .ok()
                    .filter(|s| s.starts_with('['))
                    .unwrap_or_else(|| "[]".into());
            }
            ("spira-lc", Some("ship-status")) => {
                let waiting = if self.unshipped.get() {
                    "{\"rev\":2}"
                } else {
                    "null"
                };
                ran.out = format!("{{\"head\":2,\"oldest_unshipped\":{waiting}}}");
            }
            ("spira-lc", Some("lease")) => {
                let named = if self.holds_lease.get() { "me" } else { "" };
                let error = if self.lease_unanswered.get() {
                    ",\"error\":\"S3 did not answer\""
                } else {
                    ""
                };
                // `holds` is false, as from an lc-serve that has not extended yet.
                ran.out = format!(
                    "{{\"this_installation\":\"me\",\"holds\":false,\"installation\":\"{named}\"{error}}}"
                );
            }
            ("spira-lc", Some("admin-restore")) if argv.contains(&"--out") => {
                let held = newest(&after("--from").join("snapshot"));
                let held = held.filter(|s| s.starts_with('['));
                write(&after("--out"), held.as_deref().unwrap_or("the old store"));
            }
            ("lc-backup.sh", Some("heads")) => {
                for db in &argv[2..] {
                    let at = self.home.join("dolt").join(db).join(".dolt/loaded");
                    let head = fs::read_to_string(at).unwrap_or_default().replace(' ', "-");
                    ran.out.push_str(&format!("{db} {head} 0\n"));
                }
            }
            ("lc-backup.sh", Some("restore")) => {
                let (from, db) = (after("--from"), after("--db"));
                let held = newest(&from.join(&db).join("files"));
                let held = held.filter(|s| s.starts_with("planning "));
                write(
                    &after("--into").join(db).join(".dolt/loaded"),
                    held.as_deref().unwrap_or("the old database"),
                );
            }
            ("world", Some("stop")) if self.home.join("run").is_dir() => {
                write(&self.home.join("run/world.halted"), "stopped");
            }
            ("testenv", _) if argv.contains(&"--no-build") => {
                ran.code = spira_config::recipe::IMAGE_ABSENT_RC;
            }
            _ => {}
        }
        ran
    }

    fn pause(&self, _: Duration) {}
}

#[test_id(tbg594b)]
#[test]
fn a_file_is_uploaded_once_and_a_manifest_only_when_something_changed() {
    let w = World::make();
    let files = || fs::read_dir(w.backup().join(ship::FILES)).unwrap().count();
    let manifests = || {
        fs::read_dir(w.backup().join(ship::MANIFESTS))
            .unwrap()
            .count()
    };
    w.ship(1);
    let sent = files();
    assert_eq!(w.ship(2), "unchanged since the last upload");
    assert_eq!((files(), manifests()), (sent, 1));
    write(&w.old().join("run/mail/operator/new/2"), "another");
    w.ship(3);
    assert_eq!((files(), manifests()), (sent + 1, 2));
    let mut all = BTreeMap::new();
    everything(&w.backup(), &mut all);
    for (path, bytes) in all {
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(&w.token), "{}", path.display());
        assert!(!text.contains("PRIVATE KEY"), "{}", path.display());
    }
}

#[test_id(t2vpt5v)]
#[test]
fn a_move_carries_the_five_things_and_the_newest_stores_and_a_second_run_changes_nothing() {
    let w = World::make();
    w.ship(1);
    w.stores();
    w.install_new();
    let new = w.new_home();
    let host = Stand::default();
    let report = w.arrive(&host, &w.to()).unwrap();
    assert!(report.ready, "{}", report.text);
    assert!(!report.text.contains(&w.token), "{}", report.text);
    for named in [
        "spira.broker_gh_token",
        "spira.gh_app_key",
        "lc-backup.env",
        "spira.agent: ",
    ] {
        assert!(report.text.contains(named), "{named}: {}", report.text);
    }

    let doc = config::load(&w.toml(&new)).unwrap();
    let at = |k: &str| spira_config::get_path(&doc, k).unwrap_or_default();
    let h = new.display().to_string();
    assert_eq!(at("persona.concierge.model"), "newest-model");
    assert_eq!(at("spira.agent"), format!("{h}/claude"));
    assert_eq!(at("spira.db"), format!("{h}/db"));
    assert_eq!(at("spira.wiki"), format!("{h}/brain"));
    assert_eq!(at("spira.lc_backup_url"), w.to());
    assert_eq!(at("repo.alpha.path"), format!("{h}/repos/alpha"));
    git_at(
        &new.join("repos/alpha"),
        2,
        &["rev-parse", "--verify", "local/main"],
    );

    assert_eq!(read(&new.join("run/cr/001/page.md")), "review one");
    assert!(new.join("run/cr/012").is_dir(), "an open review stays open");
    assert_eq!(read(&new.join("run/mail/operator/new/1")), "a message");
    let cwd = format!("{h}/brain");
    assert_eq!(
        read(&new.join("run/concierge-session")),
        format!("{SESSION}\n{cwd}\n")
    );
    let transcript = format!(".claude/projects/{}/{SESSION}.jsonl", mangle(&cwd));
    assert_eq!(read(&new.join(transcript)), "{\"said\":1}\n");

    let off = new.join("run/move/offbox");
    assert!(off.join("snapshot").join(snapshot_name(9)).is_file());
    assert!(!off.join("snapshot").join(snapshot_name(3)).exists());
    assert!(off.join("revlog").join(run_name(10, 11)).is_file());
    assert!(!off.join("revlog").join(run_name(4, 9)).exists());
    assert!(off.join("spira/files/bbbb").is_file() && !off.join("spira/files/aaaa").exists());

    assert_eq!(read(&new.join("run/lc-control.db")), "the old store");
    assert_eq!(
        read(&new.join("run/move/before/lc-control.db")),
        "the fresh store"
    );
    assert!(new.join("run/move/before/statutes/s").is_file() && !new.join("run/statutes").exists());
    assert!(new.join("dolt/spira/.dolt/loaded").is_file());
    assert!(new.join("run/move/before/spira/.dolt/fresh").is_file());
    assert!(read(&new.join("db/.beads/metadata.json")).contains("\"spira\""));
    assert_eq!(read(&new.join("run/test-registry.sqlite")), "registry");

    let stops: Vec<String> = host
        .ran
        .borrow()
        .iter()
        .filter_map(|c| c.strip_prefix("supervise stop ").map(String::from))
        .collect();
    assert_eq!(
        stops,
        [
            "spira-x.timer",
            "lc-serve.service",
            "spira-runtime-prod.service",
            "spira-x.service",
            "dolt-beads.service"
        ]
    );
    assert_eq!(host.count("testenv container image --tree"), 1);
    assert_eq!(host.count("world start"), 0);
    assert_eq!(host.count("doctor --needs"), 1);

    let mut before = BTreeMap::new();
    everything(&new, &mut before);
    let again = Stand::default();
    w.arrive(&again, &w.to()).unwrap();
    let mut after = BTreeMap::new();
    everything(&new, &mut after);
    assert!(before == after, "a second run changed a file");
    assert_eq!(again.ran.borrow().len(), 3, "{:?}", again.ran.borrow());
}

#[test_id(tmxl40f)]
#[test]
fn a_move_stopped_at_any_step_goes_on_and_never_replaces_a_started_installation() {
    let w = World::make();
    w.ship(1);
    w.stores();
    w.install_new();
    let new = w.new_home();
    let host = Stand::default();
    for stop in [
        "git clone",
        "spira-install",
        "world stop",
        "spira-lc admin-restore --",
        "supervise start lc-serve.service",
        "testenv container image --tree",
    ] {
        *host.fails.borrow_mut() = Some(stop);
        let why = w.arrive(&host, &w.to()).map(|r| r.text).unwrap_err();
        assert!(why.contains("Run the same command again"), "{stop}: {why}");
        let elsewhere = format!("{}-2", w.to());
        let why = w.arrive(&host, &elsewhere).map(|r| r.text).unwrap_err();
        assert!(why.contains("was begun"), "{why}");
    }
    assert!(w.arrive(&host, &w.to()).unwrap().ready);
    assert_eq!(read(&new.join("run/lc-control.db")), "the old store");
    assert_eq!(
        read(&new.join("run/move/before/lc-control.db")),
        "the fresh store"
    );
    assert!(new.join("run/move/before/spira/.dolt/fresh").is_file());

    fs::remove_dir_all(new.join("run/move")).unwrap();
    write(&new.join("run/world.started"), "then");
    let why = w.arrive(&host, &w.to()).map(|r| r.text).unwrap_err();
    assert!(why.contains("has been started"), "{why}");
    fs::remove_file(new.join("run/world.started")).unwrap();
    write(&w.dir.path().join("new-backup/snapshot/1"), "used");
    let why = w.arrive(&host, &w.to()).map(|r| r.text).unwrap_err();
    assert!(why.contains("uploaded to before"), "{why}");
}

impl World {
    /// What `home` holds, as its lc-serve and lc-backup had uploaded it to `backup`.
    fn upload(&self, home: &Path, backup: &Path, rev: u64) {
        let items = read(&home.join("run/lc-control.db"));
        write(&backup.join("snapshot").join(snapshot_name(rev)), &items);
        write(&backup.join("sum").join(snapshot_name(rev)), "sum");
        write(
            &backup.join("spira/manifests/20260101-h1"),
            "5:__DOLT__:l:r:g:aaaa:1",
        );
        let planning = read(&home.join("dolt/spira/.dolt/loaded"));
        write(&backup.join("spira/files/aaaa"), &planning);
        write(&backup.join("archive/test-registry-1.sqlite"), "registry");
        self.ship_from(home, backup, rev);
    }

    fn handover(&self, home: &Path, host: &Stand) -> Result<String, String> {
        handover(host, &self.toml(home), &home.join("releases/current"))
    }

    /// `world start`, and the work then done.
    fn work(&self, home: &Path, when: &str) {
        let _ = fs::remove_file(home.join("run/world.halted"));
        write(&home.join("run/world.started"), when);
        write(&home.join("run/lc-control.db"), &items(when));
        write(
            &home.join("dolt/spira/.dolt/loaded"),
            &format!("planning {when}"),
        );
    }
}

fn items(version: &str) -> String {
    format!("[{{\"bead_id\":\"sp-live\",\"version\":\"{version}\",\"state\":\"READY\"}}]")
}

fn set_aside(homes: &[&Path]) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for home in homes {
        for kept in ["run/move/before", "run/move.earlier/before"] {
            if home.join(kept).is_dir() {
                everything(&home.join(kept), &mut all);
            }
        }
    }
    all
}

fn has_latest(home: &Path, version: &str) {
    assert_eq!(read(&home.join("run/lc-control.db")), items(version));
    assert_eq!(
        read(&home.join("dolt/spira/.dolt/loaded")),
        format!("planning {version}")
    );
}

/// `arrive` on `home` refuses, saying `why`, and changes no file.
fn refused(w: &World, home: &Path, host: &Stand, from: &str, to: &str, why: &str) {
    let mut before = BTreeMap::new();
    everything(home, &mut before);
    let said = w
        .arrive_on(home, host, from, to)
        .map(|r| r.text)
        .unwrap_err();
    assert!(said.contains(why), "{why}: {said}");
    let mut after = BTreeMap::new();
    everything(home, &mut after);
    assert!(before == after, "{why}: a refusal changed a file");
}

fn there_and_back(lease: bool) {
    let w = World::make();
    let (a, b) = (w.old(), w.new_home());
    let url = |n: &str| format!("file://{}", w.dir.path().join(n).display());
    let on = |home: &Path| Stand {
        home: home.to_path_buf(),
        ..Stand::default()
    };
    let (on_a, on_b) = (on(&a), on(&b));
    w.install_new();
    if lease {
        let toml = w.toml(&a);
        let mut doc: toml::Table = toml::from_str(&read(&toml)).unwrap();
        doc["spira"]
            .as_table_mut()
            .unwrap()
            .insert("lease_url".into(), "s3://bucket/lease".into());
        write(&toml, &toml::to_string(&doc).unwrap());
    }
    w.release_into(&a);
    let answered: Vec<(&str, Writer)> = [
        "spira.run",
        "spira.db",
        "spira.dolt_data",
        "spira.releases",
        "spira.agent",
    ]
    .map(|k| (k, Writer::Install))
    .to_vec();
    writers::record(&w.toml(&a), &read(&w.toml(&a)), &answered).unwrap();
    write(
        &a.join("db/.beads/metadata.json"),
        "{\"dolt_database\":\"spira\"}",
    );
    write(&a.join("run/mail/operator/new/2"), "to be deleted");
    let run = a.join("run");
    for id in ["sp-held", "sp-lifted"] {
        scoped_stop::reserve(&run, id, "them", "by hand", "", 5).unwrap();
    }
    w.work(&a, "a1");

    // A hands over to B.
    let why = w.handover(&a, &on_a).unwrap_err();
    assert!(why.contains("not halted"), "{why}");
    write(&a.join("run/world.halted"), "handing over");
    on_a.unshipped.set(true);
    let why = w.handover(&a, &on_a).unwrap_err();
    assert!(why.contains("admin-ship-drain"), "{why}");
    on_a.unshipped.set(false);
    *on_a.fails.borrow_mut() = Some("lc-backup.sh complete");
    let why = w.handover(&a, &on_a).unwrap_err();
    assert!(why.contains("lc-backup.sh run"), "{why}");
    assert!(!a.join("run/handover.json").exists());
    w.upload(&a, &w.dir.path().join("u0"), 1);
    w.handover(&a, &on_a).unwrap();
    assert!(
        w.arrive_on(&b, &on_b, &url("u0"), &url("u1"))
            .unwrap()
            .ready
    );
    has_latest(&b, "a1");
    let first = set_aside(&[&a, &b]);
    assert!(!first.is_empty());

    // B works, reads a message, deletes another, and hands back.
    w.work(&b, "b1");
    let mailbox = b.join("run/mail/operator");
    fs::create_dir_all(mailbox.join("cur")).unwrap();
    fs::rename(mailbox.join("new/1"), mailbox.join("cur/1:2,S")).unwrap();
    fs::remove_file(mailbox.join("new/2")).unwrap();
    write(&b.join("run/world.halted"), "handing back");
    let theirs = b.join("run");
    scoped_stop::reserve(&theirs, "sp-held", "them", "by hand", "", 5).unwrap();
    w.upload(&b, &w.dir.path().join("u1"), 2);
    w.handover(&b, &on_b).unwrap();

    let (from, to) = (url("u1"), url("u2"));
    let record = a.join("run/handover.json");
    let kept = read(&record);
    fs::remove_file(&record).unwrap();
    refused(&w, &a, &on_a, &from, &to, "no record of a handover");
    write(&record, &kept);
    fs::remove_file(a.join("run/world.halted")).unwrap();
    refused(&w, &a, &on_a, &from, &to, "not halted");
    write(&a.join("run/world.halted"), "handing over");
    write(&a.join("run/world.started"), "later");
    refused(&w, &a, &on_a, &from, &to, "started since");
    write(&a.join("run/world.started"), "a1");
    write(&a.join("run/lc-control.db"), &items("a1-more"));
    refused(
        &w,
        &a,
        &on_a,
        &from,
        &to,
        "items in the control store changed",
    );
    write(&a.join("run/lc-control.db"), &items("a1"));
    write(&a.join("dolt/spira/.dolt/loaded"), "planning more");
    refused(&w, &a, &on_a, &from, &to, "the planning store changed");
    write(&a.join("dolt/spira/.dolt/loaded"), "planning a1");
    for silent in ["spira-lc list", "lc-backup.sh heads"] {
        on_a.down.set(Some(silent));
        refused(&w, &a, &on_a, &from, &to, "cannot tell");
    }
    on_a.down.set(None);
    // Units that were stopped are started and asked again.
    let started = on_a.count("supervise start lc-serve.service");
    *on_a.fails.borrow_mut() = Some("spira-lc list");
    write(&a.join("run/lc-control.db"), &items("a1-more"));
    refused(
        &w,
        &a,
        &on_a,
        &from,
        &to,
        "items in the control store changed",
    );
    write(&a.join("run/lc-control.db"), &items("a1"));
    assert_eq!(on_a.count("supervise start lc-serve.service"), started + 1);
    if lease {
        on_a.holds_lease.set(true);
        refused(
            &w,
            &a,
            &on_a,
            &from,
            &to,
            "holds the active-installation lease",
        );
        on_a.holds_lease.set(false);
        on_a.lease_unanswered.set(true);
        refused(&w, &a, &on_a, &from, &to, "S3 did not answer");
        on_a.lease_unanswered.set(false);
    } else {
        assert_eq!(on_a.count("spira-lc lease"), 0);
    }

    // Set after the handover: both stay.
    scoped_stop::reserve(&run, "sp-later", "them", "since", "", 9).unwrap();
    write(&a.join("run/mail/operator/new/3"), "arrived since");
    // Work done after the first look is found before the install writes over the sign of it.
    on_a.meanwhile.set(true);
    let why = w
        .arrive_on(&a, &on_a, &from, &to)
        .map(|r| r.text)
        .unwrap_err();
    assert!(why.contains("the planning store changed"), "{why}");
    assert_eq!(on_a.count("spira-install"), 0);
    write(&a.join("dolt/spira/.dolt/loaded"), "planning a1");
    on_a.install_writes.set(true);
    for stop in ["spira-install", "supervise start lc-serve.service"] {
        *on_a.fails.borrow_mut() = Some(stop);
        let why = w
            .arrive_on(&a, &on_a, &from, &to)
            .map(|r| r.text)
            .unwrap_err();
        assert!(why.contains("Run the same command again"), "{stop}: {why}");
    }
    assert!(w.arrive_on(&a, &on_a, &from, &to).unwrap().ready);
    has_latest(&a, "b1");
    assert_eq!(
        scoped_stop::reserved_ids(&run)
            .into_iter()
            .collect::<Vec<_>>(),
        ["sp-later"]
    );
    // As lc-serve does on first serving the restored store.
    carried_stops::apply(&run, &carried_stops::capture(&theirs).unwrap(), 10).unwrap();
    assert_eq!(
        scoped_stop::reserved_ids(&run)
            .into_iter()
            .collect::<Vec<_>>(),
        ["sp-held", "sp-later"]
    );
    assert!(a
        .join("run/move/before/scoped-stops/reserve-sp-lifted.json")
        .is_file());
    let mail = a.join("run/mail/operator");
    assert!(mail.join("cur/1:2,S").is_file() && !mail.join("new/1").exists());
    assert!(!mail.join("new/2").exists() && mail.join("new/3").is_file());
    assert_eq!(
        read(&a.join("run/move/before/the-mail/operator/new/1")),
        "a message"
    );
    assert_eq!(read(&a.join("run/move/before/lc-control.db")), items("a1"));
    let second = set_aside(&[&a, &b]);
    for (path, bytes) in &first {
        assert_eq!(second.get(path), Some(bytes), "{}", path.display());
    }
    let mut before = BTreeMap::new();
    everything(&a, &mut before);
    w.arrive_on(&a, &on_a, &from, &to).unwrap();
    let mut after = BTreeMap::new();
    everything(&a, &mut after);
    assert!(before == after, "a finished move run again changed a file");

    // And to B once more, which has arrived before.
    w.work(&a, "a2");
    write(&a.join("run/world.halted"), "handing over again");
    w.upload(&a, &w.dir.path().join("u2"), 3);
    w.handover(&a, &on_a).unwrap();
    assert!(
        w.arrive_on(&b, &on_b, &url("u2"), &url("u3"))
            .unwrap()
            .ready
    );
    has_latest(&b, "a2");
    let third = set_aside(&[&a, &b]);
    for (path, bytes) in &second {
        // B's first move is now the earlier one.
        let moved = match path.strip_prefix(b.join("run/move")) {
            Ok(rest) => b.join("run/move.earlier").join(rest),
            Err(_) => path.clone(),
        };
        assert_eq!(third.get(&moved), Some(bytes), "{}", path.display());
    }
    assert_eq!(read(&b.join("run/move/before/lc-control.db")), items("b1"));
}

#[test_id(tfvtvsp)]
#[test]
fn a_machine_that_handed_over_receives_again_and_any_other_is_refused_without_a_lease() {
    there_and_back(false);
}

#[test_id(torgj24)]
#[test]
fn a_machine_that_handed_over_receives_again_and_any_other_is_refused_with_a_lease() {
    there_and_back(true);
}
