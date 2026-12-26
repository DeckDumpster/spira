// A restore drill run as the tree's own `spira/lc-backup.sh`, with stubs of `spira-lc`, `dolt` and
// `mail` on PATH. It spawns the script, so it is an integration test: a unit test calls no binary.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use testkit::ClearedEnv as _;

use spira_otel::metrics::fixture::Capture;
use testkit::{await_file, write_exe, TempDir};

const SPIRA_CONFIG: &str = "#!/bin/bash\ncase \"$1\" in resolve) cat \"$STUB_RESOLVED\" ;; env-bootstrap) ;; *) exit 1 ;; esac\n";
const BLOCK: &str = "echo $$ > \"$STUB_BLOCKED\"\nexec sleep 3600\n";
const HEAD: &str = "h1";

fn repo() -> PathBuf {
    testkit::manifest_dir().join("..").canonicalize().unwrap()
}

struct Rig {
    dir: TempDir,
    store: bool,
    sink: Capture,
}

impl Rig {
    fn new(store: bool) -> Rig {
        let dir = TempDir::new("lc-backup-drill");
        let rel = dir.join("rel");
        std::fs::create_dir_all(rel.join("bin")).unwrap();
        std::os::unix::fs::symlink(repo().join("spira"), rel.join("spira")).unwrap();
        let shown = |p: PathBuf| p.display().to_string();
        let (run, drill, sync, data) = (
            dir.join("run"),
            dir.join("scratch"),
            dir.join("sync"),
            dir.join("data"),
        );
        std::fs::create_dir_all(data.join("beads").join(".dolt")).unwrap();
        std::fs::create_dir_all(data.join(".dolt")).unwrap();
        std::fs::write(data.join(".dolt/sql-server.info"), "1:3307:stub").unwrap();
        std::fs::create_dir_all(&run).unwrap();
        std::fs::write(run.join("lc-backup.beads.ok"), format!("1 {HEAD}\n")).unwrap();
        let store_path = if store {
            shown(dir.join("store"))
        } else {
            String::new()
        };
        let sink = Capture::start();
        let toml = spira_config::process::fixture_toml(
            &dir,
            &[
                ("SPIRA_PROD", &shown(rel.join("spira"))),
                ("SPIRA_RUN", &shown(run)),
                ("SPIRA_LC_BACKUP_DRILL_DIR", &shown(drill)),
                ("SPIRA_LC_BACKUP_SYNC_DIR", &shown(sync)),
                ("SPIRA_LC_BACKUP_DB", "beads"),
                ("SPIRA_LC_BACKUP_URL", "s3://bucket"),
                ("SPIRA_LC_STORE_PATH", &store_path),
                ("SPIRA_DOLT_DATA", &shown(data)),
                ("SPIRA_DB", ""),
                ("SPIRA_METRICS_ENDPOINT", &sink.addr),
            ],
        );
        let doc = spira_config::validate(&std::fs::read_to_string(&toml).unwrap()).unwrap();
        let spira = repo().join("spira");
        let resolved = spira_config::resolve::resolve(spira_config::resolve::ResolveInput {
            env: &BTreeMap::new(),
            home: &spira,
            repo: &repo(),
            toml: Some(&doc),
            conf_d: &spira.join("conf.d"),
        })
        .unwrap_or_else(|_| panic!("the fixture config resolves"));
        std::fs::write(dir.join("resolved.sh"), resolved.to_sh_all()).unwrap();
        write_exe(rel.join("bin").join("spira-config"), SPIRA_CONFIG);
        let bin = dir.join("stubs");
        std::fs::create_dir_all(&bin).unwrap();
        write_exe(
            bin.join("spira-lc"),
            &format!(
                "#!/bin/bash\ncase \"$1\" in admin-backup-times) exec {} \"$@\" ;; admin-drill) [ -z \"$STUB_BLOCK_CONTROL\" ] || {{ {BLOCK} }} ;; admin-dolt-assemble) echo '{HEAD} x 1 m-{HEAD}' ;; esac\n",
                testkit::bin_exe("spira-lc").display()
            ),
        );
        write_exe(
            bin.join("dolt"),
            &format!("#!/bin/bash\ncase \" $* \" in ' backup restore '*) {BLOCK} ;; *' sql -q '*) [ -z \"$STUB_BUSY\" ] || {{ echo $$ > \"$STUB_BLOCKED\"; exit 1; }} ;; esac\nexit 0\n"),
        );
        write_exe(
            bin.join("mail"),
            "#!/bin/bash\necho \"$*\" >> \"$STUB_MAIL\"\n",
        );
        Rig { dir, store, sink }
    }

    fn declare(&self, key: &str, value: &str) {
        let toml = self.dir.join(spira_config::FILE_NAME);
        let set = Command::new(testkit::bin_exe("spira-config"))
            .args(["set", &format!("spira.{key}"), value])
            .arg(&toml)
            .output()
            .expect("spira-config runs");
        assert!(set.status.success());
        let doc = spira_config::validate(&std::fs::read_to_string(&toml).unwrap()).unwrap();
        let spira = repo().join("spira");
        let resolved = spira_config::resolve::resolve(spira_config::resolve::ResolveInput {
            env: &BTreeMap::new(),
            home: &spira,
            repo: &repo(),
            toml: Some(&doc),
            conf_d: &spira.join("conf.d"),
        })
        .unwrap_or_else(|_| panic!("the fixture config resolves"));
        std::fs::write(self.dir.join("resolved.sh"), resolved.to_sh_all()).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let d = self.dir.path();
        let mut c = Command::new(repo().join("spira").join("lc-backup.sh"));
        c.args(args)
            .env_cleared()
            .env("HOME", d)
            .env(
                "PATH",
                format!(
                    "{}:{}:{}",
                    d.join("stubs").display(),
                    d.join("rel/bin").display(),
                    testkit::script_path()
                ),
            )
            .env("SPIRA_TOML", d.join(spira_config::FILE_NAME))
            .env("SPIRA_RELEASE", d.join("rel"))
            .env("STUB_RESOLVED", d.join("resolved.sh"))
            .env("STUB_BLOCKED", d.join("blocked"))
            .env("STUB_MAIL", d.join("mail.log"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if self.store {
            c.env("STUB_BLOCK_CONTROL", "1");
        }
        c
    }

    fn scratch(&self) -> Vec<String> {
        let dir = self.dir.join("scratch");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|r| {
                r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }

    fn mail(&self) -> String {
        std::fs::read_to_string(self.dir.join("mail.log")).unwrap_or_default()
    }

    fn verdict(&self, db: &str) -> String {
        std::fs::read_to_string(
            self.dir
                .join("run/lc-backup")
                .join(db)
                .join("drill.verdict"),
        )
        .unwrap_or_default()
    }

    /// Runs the drill until its stub blocks, then stops it as an operator does.
    fn stop_drill(&self, args: &[&str], env: &[(&str, &str)]) -> std::process::ExitStatus {
        let mut child = testkit::ChildGuard::spawn(self.command(args).envs(env.iter().copied()));
        let marker = self.dir.join("blocked");
        // The drill's blocking stub writes the marker, after a dozen new scripts, each of which a
        // Mac inspects in turn with every other new one on the machine.
        let within = if cfg!(target_os = "macos") { 120 } else { 30 };
        await_file(&marker, std::time::Duration::from_secs(within), |m| {
            m.exists().then_some(())
        });
        assert!(
            env.iter().any(|(k, _)| *k == "STUB_BUSY") || !self.scratch().is_empty(),
            "the drill holds a scratch directory while it runs"
        );
        // SAFETY: plain signal(2) to the script's own pid, as `systemctl stop` sends the main process.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        child.wait()
    }
}

fn explain(rig: &Rig, result: &str, status: &str, verdict: Option<&str>) -> String {
    if let Some(v) = verdict {
        let f = rig.dir.join("run/lc-backup/beads/drill.verdict");
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, v).unwrap();
    }
    let out = rig
        .command(&["explain-drill"])
        .env("SERVICE_RESULT", result)
        .env("EXIT_STATUS", status)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn unit() -> String {
    std::fs::read_to_string(repo().join("systemd/lc-backup-drill.service")).unwrap()
}

#[test_id(tf8bmmk)]
#[test]
fn a_control_drill_stopped_by_the_operator_removes_its_scratch_directory_and_records_a_stop() {
    let rig = Rig::new(true);
    let status = rig.stop_drill(&["drill"], &[]);
    assert_eq!(rig.scratch(), Vec::<String>::new());
    assert_eq!(
        status.code(),
        Some(0),
        "an operator stop leaves the script's exit clean"
    );
    assert_eq!(
        rig.verdict("control").trim(),
        "lc-backup: drill: stopped by the operator during admin-drill"
    );
    assert!(!rig.dir.join("run/lc-backup/control/drill.ok").exists());
}

#[test_id(tir9x25)]
#[test]
fn a_per_database_drill_stopped_by_the_operator_removes_its_scratch_directory_and_records_a_stop() {
    let rig = Rig::new(false);
    let ok = rig.dir.join("run/lc-backup/beads/drill.ok");
    std::fs::create_dir_all(ok.parent().unwrap()).unwrap();
    std::fs::write(&ok, "1700000000\n").unwrap();
    let status = rig.stop_drill(&["drill"], &[]);
    assert_eq!(rig.scratch(), Vec::<String>::new());
    assert_eq!(status.code(), Some(0));
    assert_eq!(
        rig.verdict("beads").trim(),
        "lc-backup: drill: stopped by the operator during restore"
    );
    assert_eq!(
        std::fs::read_to_string(&ok).unwrap(),
        "1700000000\n",
        "the last passing drill still counts"
    );
    let said = explain(&rig, "signal", "TERM", None);
    assert!(
        said.contains("stopped by the operator during restore"),
        "{said}"
    );
    assert_eq!(rig.mail(), "");
    explain(&rig, "timeout", "TERM", None);
    assert!(
        rig.mail().contains(
            "restore drill FAILED — lc-backup: drill: hit TimeoutStartSec during restore"
        ),
        "{}",
        rig.mail()
    );
}

#[test_id(teqyv2b)]
#[test]
fn a_drill_stopped_while_it_waits_for_a_quiet_store_records_the_stop_for_each_database() {
    let rig = Rig::new(false);
    let status = rig.stop_drill(&["drill"], &[("STUB_BUSY", "1")]);
    assert_eq!(status.code(), Some(0));
    assert_eq!(
        rig.verdict("beads").trim(),
        "lc-backup: drill: stopped by the operator during quiet wait"
    );
    assert!(!rig.dir.join("run/lc-backup/beads/drill.ok").exists());
}

#[test_id(tkdikp1)]
#[test]
fn explain_drill_reports_an_operator_stop_as_stopped_and_sends_no_failure_mail() {
    let rig = Rig::new(false);
    let said = explain(
        &rig,
        "signal",
        "TERM",
        Some("lc-backup: drill: stopped by the operator during restore\n"),
    );
    assert!(
        said.contains("stopped by the operator during restore"),
        "{said}"
    );
    assert_eq!(rig.mail(), "");
    let said = explain(&rig, "signal", "TERM", None);
    assert!(said.contains("stopped by the operator"), "{said}");
    assert_eq!(rig.mail(), "");
}

#[test_id(tefww4f)]
#[test]
fn explain_drill_still_mails_a_timeout_and_a_failing_exit_and_any_other_signal() {
    for (result, status, verdict) in [
        (
            "timeout",
            "TERM",
            "lc-backup: drill: stopped by the operator during restore\n",
        ),
        ("exit-code", "1", "lc-backup: drill: beads: counts differ\n"),
        ("signal", "KILL", ""),
    ] {
        let rig = Rig::new(false);
        let said = explain(
            &rig,
            result,
            status,
            Some(verdict).filter(|v| !v.is_empty()),
        );
        let mail = rig.mail();
        assert!(mail.contains("restore drill FAILED"), "{result}: {mail}");
        assert!(said.contains("lc-backup: drill:"), "{result}: {said}");
        if result == "timeout" {
            assert!(
                mail.contains("hit TimeoutStartSec during restore"),
                "{mail}"
            );
            assert!(!mail.contains("stopped by the operator"), "{mail}");
        }
    }
}

#[test_id(tc9rj86)]
#[test]
fn the_drill_unit_leaves_a_clean_script_exit_unfailed_and_keeps_its_timeout_and_post_step() {
    let text = unit();
    let line = |want: &str| text.lines().any(|l| l == want);
    assert!(line("Type=oneshot") && line("TimeoutStartSec=8h"), "{text}");
    assert!(text
        .lines()
        .any(|l| l.starts_with("ExecStopPost=") && l.ends_with("lc-backup.sh explain-drill")));
    for key in [
        "KillMode=",
        "SuccessExitStatus=",
        "Restart=",
        "RestartPreventExitStatus=",
    ] {
        assert!(
            !text.lines().any(|l| l.starts_with(key)),
            "{key} would change what a stop leaves: {text}"
        );
    }
}

impl Rig {
    /// The drill times pushed so far, by store.
    fn told(&self) -> BTreeMap<String, f64> {
        self.sink
            .samples(0)
            .into_iter()
            .filter(|s| s.name == "spira_restore_drill_ok_at")
            .map(|s| (s.label("store").unwrap().to_string(), s.value))
            .collect()
    }

    fn passed_before(&self, store: &str, at: u64) {
        let ok = self.dir.join("run/lc-backup").join(store).join("drill.ok");
        std::fs::create_dir_all(ok.parent().unwrap()).unwrap();
        std::fs::write(ok, format!("{at}\n")).unwrap();
    }
}

fn stores(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

#[test_id(t15ejof)]
#[test]
fn a_failing_drill_tells_each_stores_previous_pass() {
    let rig = Rig::new(false);
    rig.passed_before("beads", 1700000000);
    std::fs::remove_file(rig.dir.join("run/lc-backup.beads.ok")).unwrap();
    let out = rig.command(&["drill"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(rig.told(), stores(&[("beads", 1700000000.0)]));
}

#[test_id(ttqwq64)]
#[test]
fn a_deferred_drill_tells_each_stores_previous_pass() {
    let rig = Rig::new(false);
    rig.passed_before("beads", 1700000000);
    std::fs::remove_file(rig.dir.join("data/.dolt/sql-server.info")).unwrap();
    rig.declare("lc_backup_drill_wait_secs", "0");
    let out = rig.command(&["drill"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(rig.verdict("beads").contains("DEFERRED"));
    assert_eq!(rig.told(), stores(&[("beads", 1700000000.0)]));
}

#[test_id(t8jh2f5)]
#[test]
fn an_operator_stopped_drill_tells_the_previous_pass_and_the_control_store() {
    let rig = Rig::new(true);
    rig.passed_before("beads", 1700000000);
    rig.stop_drill(&["drill"], &[]);
    assert_eq!(
        rig.told(),
        stores(&[("beads", 1700000000.0), ("control", 0.0)])
    );
}

#[test_id(tqszsxy)]
#[test]
fn a_drill_of_one_store_tells_every_drilled_store() {
    let rig = Rig::new(true);
    rig.passed_before("control", 1700000001);
    std::fs::remove_file(rig.dir.join("run/lc-backup.beads.ok")).unwrap();
    rig.command(&["drill", "--db", "beads"]).output().unwrap();
    assert_eq!(
        rig.told(),
        stores(&[("beads", 0.0), ("control", 1700000001.0)])
    );
}
