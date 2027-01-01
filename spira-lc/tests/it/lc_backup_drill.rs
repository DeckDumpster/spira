//! `lc-backup.sh` as an operator runs it, on a real dolt database: the restore drill moves the
//! bytes the data needs, whatever churn the database has been through, and a live database is
//! reached only through its running server.

use crate::{home, text, World};
use spira_otel::metrics::fixture::{Capture, Sample};
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::Path;
use std::process::{Command, Stdio};
use testkit::ChildGuard;
use testkit::ClearedEnv as _;

const DB: &str = "hist";
const CHURN_ROUNDS: usize = 8;

/// A port held for the life of the returned socket, which is bound and never listened on: it
/// refuses connections, nothing else can bind the port without SO_REUSEADDR, and a server that
/// sets it, as Go's listeners do, can still listen on it.
#[cfg(target_os = "linux")]
fn held_port() -> (std::os::fd::OwnedFd, u16) {
    use std::os::fd::FromRawFd;
    // SAFETY: plain socket(2)/fcntl(2)/setsockopt(2)/bind(2)/getsockname(2) calls on a descriptor owned
    // from here on.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
        assert!(fd >= 0, "socket: {}", std::io::Error::last_os_error());
        let owned = std::os::fd::OwnedFd::from_raw_fd(fd);
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        let on: libc::c_int = 1;
        let set = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&on as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        assert_eq!(set, 0, "setsockopt: {}", std::io::Error::last_os_error());
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
        let size = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
        let bound = libc::bind(fd, (&addr as *const libc::sockaddr_in).cast(), size);
        assert_eq!(bound, 0, "bind: {}", std::io::Error::last_os_error());
        let mut len = size;
        let named = libc::getsockname(fd, (&mut addr as *mut libc::sockaddr_in).cast(), &mut len);
        assert_eq!(named, 0, "getsockname: {}", std::io::Error::last_os_error());
        (owned, u16::from_be(addr.sin_port))
    }
}

/// A Mac lets no second socket bind a held port, whatever either sets. The port is one no program
/// is given by asking for any: below that range, and of this process's own number.
#[cfg(target_os = "macos")]
fn held_port() -> ((), u16) {
    let first = 20_000 + (std::process::id() % 20_000) as u16;
    let free = |p: &u16| std::net::TcpListener::bind(("127.0.0.1", *p)).is_ok();
    ((), (first..).find(free).expect("a free port"))
}

struct Backup {
    w: World,
    port: u16,
    #[cfg(target_os = "linux")]
    _held: std::os::fd::OwnedFd,
    #[cfg(target_os = "macos")]
    _held: (),
    server: Option<ChildGuard>,
    run: std::path::PathBuf,
}

impl Backup {
    /// The database served, as the store unit serves it.
    fn new() -> Backup {
        let mut b = Backup::unserved(30);
        b.start_server();
        b
    }

    /// The database on disk with no server over it.
    fn unserved(drill_wait_secs: u64) -> Backup {
        let w = World::new(&[]);
        let (held, port) = held_port();
        let d = |p: &str| w.dir.join(p).display().to_string();
        let declared = [
            ("lc_backup_url", format!("file://{}", d("bucket"))),
            ("lc_backup_db", DB.to_string()),
            ("lc_backup_allow_local", "true".to_string()),
            ("lc_backup_sync_dir", d("sync")),
            ("lc_backup_drill_dir", d("scratch")),
            ("lc_backup_drill_wait_secs", drill_wait_secs.to_string()),
            ("beads_sql_port", port.to_string()),
            ("dolt_data", d("data")),
        ];
        for (key, value) in &declared {
            let set = Command::new(testkit::bin_exe("spira-config"))
                .args(["set", &format!("spira.{key}"), value])
                .arg(&w.toml)
                .output()
                .expect("spira-config runs");
            assert!(set.status.success(), "{}", text(&set.stderr));
        }
        let bin = w.dir.join("release/bin");
        for name in ["spira-lc", "spira-config", "spira-move"] {
            std::os::unix::fs::symlink(testkit::bin_exe(name), bin.join(name)).unwrap();
        }
        testkit::write_exe(
            bin.join("test-registry"),
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = --out ] && : > \"$2\"; shift; done\n",
        );
        std::fs::create_dir_all(w.dir.join("data").join(DB)).unwrap();
        let run = w.dir.join("run");
        let b = Backup {
            w,
            port,
            _held: held,
            server: None,
            run,
        };
        b.dolt(&["config", "--global", "--add", "user.name", "fixture"]);
        b.dolt(&[
            "config",
            "--global",
            "--add",
            "user.email",
            "fixture@example.invalid",
        ]);
        b.dolt(&["config", "--global", "--add", "metrics.disabled", "true"]);
        b.dolt(&["init"]);
        b.sql("CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(200))");
        b.sql(
            "INSERT INTO t SELECT a.x + 10*b.x + 100*c.x + 1000*d.x, repeat(md5(rand()), 4) \
             FROM (SELECT 0 x UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5 UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) a, \
             (SELECT 0 x UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5 UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) b, \
             (SELECT 0 x UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4 UNION SELECT 5 UNION SELECT 6 UNION SELECT 7 UNION SELECT 8 UNION SELECT 9) c, \
             (SELECT 0 x UNION SELECT 1 UNION SELECT 2 UNION SELECT 3 UNION SELECT 4) d",
        );
        b.dolt(&["add", "-A"]);
        b.dolt(&["commit", "-m", "base"]);
        b
    }

    /// Every program the script runs under a lock leaves a child behind, as dolt's detached
    /// telemetry sender does, holding every descriptor it was handed. It ends with this test
    /// process, and its pid is recorded.
    fn leave_a_child_behind_every(&self, programs: &[&str]) {
        let path = std::env::var_os("PATH").unwrap();
        let bin = self.w.dir.join("release/bin");
        for name in programs {
            let shim = bin.join(name);
            let real = self.w.dir.join(format!("real-{name}"));
            if shim.symlink_metadata().is_ok() {
                std::fs::rename(&shim, &real).unwrap();
            } else {
                let found = std::env::split_paths(&path)
                    .map(|d| d.join(name))
                    .find(|p| p.is_file())
                    .unwrap_or_else(|| panic!("{name} is on PATH"));
                std::os::unix::fs::symlink(found, &real).unwrap();
            }
            testkit::write_exe(
                shim,
                &format!(
                    "#!/bin/sh\ntail --pid={} -f /dev/null </dev/null >/dev/null 2>&1 &\necho \"{name} $!\" >> '{}'\nexec '{}' \"$@\"\n",
                    std::process::id(),
                    self.w.dir.join("left-behind").display(),
                    real.display()
                ),
            );
        }
    }

    /// Puts a `dolt` on the script's PATH that runs `body` when its arguments match `pattern`,
    /// then, as for every other call, hands over to the real one unless `body` exited.
    fn dolt_does(&self, pattern: &str, body: &str) {
        let path = std::env::var_os("PATH").unwrap();
        let real = std::env::split_paths(&path)
            .map(|d| d.join("dolt"))
            .find(|p| p.is_file())
            .expect("dolt is on PATH");
        testkit::write_exe(
            self.w.dir.join("release/bin/dolt"),
            &format!(
                "#!/bin/sh\ncase \"$*\" in {pattern}) {body} ;; esac\nexec '{}' \"$@\"\n",
                real.display()
            ),
        );
    }

    fn drill_verdict(&self) -> String {
        std::fs::read_to_string(self.run_file(&format!("lc-backup/{DB}/drill.verdict"))).unwrap()
    }

    /// Returns once the server says it accepts connections; it is killed, as a failed one is, on drop.
    fn start_server(&mut self) {
        let server = self
            .serve()
            .unwrap_or_else(|said| panic!("dolt sql-server ended before it was ready: {said}"));
        self.server = Some(server);
    }

    /// The server on `self.port`, or what it said before it ended.
    fn serve(&self) -> Result<ChildGuard, String> {
        let mut cmd = Command::new("sh");
        cmd.args([
            "-c",
            "exec dolt sql-server -l info -H 127.0.0.1 -P \"$1\" 2>&1",
            "sh",
        ])
        .arg(self.port.to_string())
        .current_dir(self.w.dir.join("data"))
        .env_cleared()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", self.w.dir.join("home"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
        let mut server = ChildGuard::spawn(&mut cmd);
        let mut out = std::io::BufReader::new(server.pipes().0.unwrap());
        let (mut said, mut line) = (String::new(), String::new());
        while !line.contains("Server ready") {
            line.clear();
            if out.read_line(&mut line).expect("the server's log reads") == 0 {
                return Err(said);
            }
            said.push_str(&line);
        }
        std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
        Ok(server)
    }

    fn served(&self, q: &str) -> String {
        let port = self.port.to_string();
        self.dolt_in(
            &self.w.dir,
            &[
                "--host",
                "127.0.0.1",
                "--port",
                &port,
                "--no-tls",
                "-u",
                "root",
                "-p",
                "",
                "--use-db",
                DB,
                "sql",
                "-r",
                "csv",
                "-q",
                q,
            ],
        )
    }

    fn address(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn stamped(&self) -> bool {
        self.run_file(&format!("lc-backup.{DB}.ok")).exists()
    }

    /// Declares a `SPIRA_RUN` so long that an entry in it can be named but not stat'ed: its
    /// absolute path passes the kernel's limit. `hold_an_unreadable_entry` makes one.
    fn runs_in_a_deep_directory(&mut self) {
        let mut deep = self.w.dir.join("deep-run");
        while deep.as_os_str().len() < libc::PATH_MAX as usize - 246 {
            deep.push(
                "d".repeat((libc::PATH_MAX as usize - 197 - deep.as_os_str().len()).min(200)),
            );
        }
        std::fs::create_dir_all(&deep).unwrap();
        self.declare("run", deep.to_str().unwrap());
        self.run = deep;
    }

    fn hold_an_unreadable_entry(&self) {
        let name = "e".repeat(250);
        let made = Command::new("mkdir")
            .arg(&name)
            .current_dir(&self.run)
            .status()
            .expect("mkdir runs");
        assert!(made.success());
        // Or the tests beside it would pass whatever directory the script queried from.
        let port = self.port.to_string();
        let out = Command::new("dolt")
            .args(["--host", "127.0.0.1", "--port", &port, "--no-tls"])
            .args([
                "-u", "root", "-p", "", "--use-db", DB, "sql", "-q", "SELECT 1",
            ])
            .current_dir(&self.run)
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.w.dir.join("home"))
            .output()
            .expect("dolt runs");
        let said = text(&out.stderr);
        assert!(!out.status.success(), "{said}");
        assert!(said.contains("failed to load database names"), "{said}");
    }

    /// A server starting on the data directory answers only if nothing left its lock held.
    fn a_server_starts_and_answers(&mut self) {
        self.start_server();
        let said = self.served("SELECT COUNT(*) FROM t");
        assert!(said.contains("5000"), "{said}");
    }

    fn db_dir(&self) -> std::path::PathBuf {
        self.w.dir.join("data").join(DB)
    }

    fn dolt_in(&self, dir: &Path, args: &[&str]) -> String {
        let out = Command::new("dolt")
            .args(args)
            .current_dir(dir)
            .env_cleared()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", self.w.dir.join("home"))
            .output()
            .expect("dolt runs");
        assert!(
            out.status.success(),
            "dolt {args:?}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        text(&out.stdout)
    }

    fn dolt(&self, args: &[&str]) -> String {
        self.dolt_in(&self.db_dir(), args)
    }

    fn sql(&self, q: &str) {
        self.dolt(&["sql", "-q", q]);
    }

    /// One day of the store: one row in `share` rewritten and committed, one backup run.
    fn day(&self, n: usize, share: usize) {
        self.served(&format!(
            "UPDATE t SET v = repeat(md5(rand()), 4) WHERE id % {share} = {}",
            n % share
        ));
        self.served(&format!("CALL DOLT_COMMIT('-Am', 'day {n}')"));
        let run = self.lc_backup(&["run"]);
        assert!(run.contains("lc-backup: uploaded hist"), "{run}");
    }

    fn lc_backup(&self, args: &[&str]) -> String {
        let (ok, said) = self.lc_backup_said(args, &[]);
        assert!(ok, "lc-backup.sh {args:?}: {said}");
        said
    }

    fn lc_backup_said(&self, args: &[&str], env: &[(&str, &str)]) -> (bool, String) {
        let out = Command::new("bash")
            .arg(home().join("lc-backup.sh"))
            .args(args)
            .env_cleared()
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.w.dir.join("release/bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env("HOME", self.w.dir.join("home"))
            .env("SPIRA_TOML", &self.w.toml)
            .env("SPIRA_HOME", home())
            .env("SPIRA_RELEASE", self.w.dir.join("release"))
            .envs(env.iter().copied())
            .output()
            .expect("lc-backup.sh runs");
        let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
        (out.status.success(), said)
    }

    /// The bytes of table files the newest backup's restore reads, as the drill's verdict says.
    fn restore_bytes(&self) -> u64 {
        let said = self.lc_backup(&["drill", "--db", DB]);
        let tail = said
            .split("restore set ")
            .nth(1)
            .unwrap_or_else(|| panic!("{said}"));
        tail.split_whitespace().next().unwrap().parse().unwrap()
    }

    /// The size the backup dir was last built at, as the run recorded it.
    fn built_bytes(&self) -> u64 {
        std::fs::read_to_string(self.w.dir.join("run/lc-backup").join(DB).join("sync.bytes"))
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    }

    /// What the data alone holds: the store as it stands, collected.
    fn collected_bytes(&self) -> u64 {
        let copy = self.w.dir.join("collected");
        let status = Command::new("cp")
            .arg("-r")
            .arg(self.db_dir())
            .arg(&copy)
            .status()
            .unwrap();
        assert!(status.success());
        self.dolt_in(&copy, &["gc"]);
        files_under(&copy.join(".dolt/noms"))
    }
}

fn files_under(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap())
        .map(|e| match e.metadata().unwrap() {
            m if m.is_dir() => files_under(&e.path()),
            m => m.len(),
        })
        .sum()
}

#[test_id(tpyxrn0)]
#[test]
fn the_drills_restore_set_is_bounded_by_the_current_data_not_by_how_much_the_store_churned() {
    let b = Backup::new();
    for n in 0..CHURN_ROUNDS {
        b.day(n, 20);
    }
    let restored = b.restore_bytes();
    let data = b.collected_bytes();
    assert!(
        restored * 2 <= data * 3,
        "the drill restores {restored} bytes of table files for {data} bytes of data after {CHURN_ROUNDS} committed days"
    );
}

#[test_id(tk5p2wn)]
#[test]
fn complete_holds_only_while_the_last_upload_has_everything_the_database_does() {
    let b = Backup::new();
    let complete = || b.lc_backup_said(&["complete"], &[]);
    let (ok, said) = complete();
    assert!(!ok && said.contains("never been uploaded"), "{said}");
    b.lc_backup(&["run"]);
    b.lc_backup(&["complete"]);
    let heads = || b.lc_backup(&["heads"]);
    let uploaded = heads();
    assert!(uploaded.trim_end().ends_with(" 0"), "{uploaded}");
    b.served("INSERT INTO t VALUES (900001, 'uncommitted')");
    assert!(heads().trim_end().ends_with(" 1"), "{}", heads());
    let (ok, said) = complete();
    assert!(!ok && said.contains("changed since"), "{said}");
    b.served("CALL DOLT_COMMIT('-Am', 'committed')");
    assert_ne!(heads(), uploaded, "a commit moves the head");
    let (ok, said) = complete();
    assert!(!ok && said.contains("changed since"), "{said}");
    b.lc_backup(&["run"]);
    b.lc_backup(&["complete"]);
}

#[test_id(tpyxrn1)]
#[test]
fn a_backup_dir_grown_past_twice_its_built_size_is_rebuilt_by_the_next_run() {
    let b = Backup::new();
    b.day(0, 2);
    let first = b.built_bytes();
    for n in 1..CHURN_ROUNDS {
        b.day(n, 2);
    }
    let built = b.built_bytes();
    assert!(built > first, "the dir was built at {first} bytes on day 0 and still at {built} after {CHURN_ROUNDS} days that rewrote half the rows");
}

#[test_id(tdsg7xl)]
#[test]
fn a_run_with_no_server_fails_naming_it_and_leaves_the_database_free_for_one() {
    let mut b = Backup::unserved(30);
    let (ok, said) = b.lc_backup_said(&["run"], &[]);
    assert!(!ok, "{said}");
    let unreached = format!("the Dolt server at {} could not be reached", b.address());
    assert!(said.contains(&unreached), "{said}");
    assert!(!b.stamped(), "{said}");
    std::fs::write(b.w.dir.join("run/lc-backup.log"), &said).unwrap();
    let (_, journal) = b.lc_backup_said(&["explain"], &[("SERVICE_RESULT", "exit-code")]);
    assert!(journal.contains(&unreached), "{journal}");
    let mark = said.lines().find(|l| l.contains("run started")).unwrap();
    std::fs::write(b.w.dir.join("run/lc-backup.log"), format!("{said}{mark}\n")).unwrap();
    let (_, journal) = b.lc_backup_said(&["explain"], &[("SERVICE_RESULT", "timeout")]);
    assert!(journal.contains("failed with no error line"), "{journal}");
    b.a_server_starts_and_answers();
}

#[test_id(tmgfw4k)]
#[test]
fn a_drill_with_the_server_killed_defers_and_leaves_the_database_free_for_one() {
    let mut b = Backup::unserved(0);
    b.start_server();
    let run = b.lc_backup(&["run"]);
    assert!(run.contains("lc-backup: uploaded hist"), "{run}");
    b.server = None;
    let (ok, said) = b.lc_backup_said(&["drill", "--db", DB], &[]);
    assert!(!ok, "{said}");
    assert!(said.contains("DEFERRED"), "{said}");
    assert!(said.contains("live store did not answer a probe"), "{said}");
    b.a_server_starts_and_answers();
}

/// The bytes a verdict line says the restore step read and wrote, each required to be positive.
fn restore_step_io(line: &str) -> (u64, u64) {
    let io = line
        .split_once(", restore ")
        .and_then(|(_, step)| step.split_once("s (read "))
        .and_then(|(_, rest)| rest.split_once(" B)"))
        .unwrap_or_else(|| panic!("no restore step figures: {line}"))
        .0;
    let (read, wrote) = io
        .split_once(" B, wrote ")
        .unwrap_or_else(|| panic!("{line}"));
    if cfg!(target_os = "macos") {
        // Its kernel keeps no count of the characters an ended child read and wrote.
        assert_eq!((read, wrote), ("?", "?"), "{line}");
        return (0, 0);
    }
    let figure = |n: &str| n.parse::<u64>().unwrap_or_else(|_| panic!("{line}"));
    let (read, wrote) = (figure(read), figure(wrote));
    assert!(read > 0 && wrote > 0, "{line}");
    (read, wrote)
}

fn names_the_restore_set(line: &str) {
    let set = line
        .split_once("; restore set ")
        .and_then(|(_, rest)| rest.split_once(" bytes"))
        .unwrap_or_else(|| panic!("no restore set bytes: {line}"))
        .0;
    assert!(set.parse::<u64>().unwrap() > 0, "{line}");
}

fn line_with<'a>(said: &'a str, mark: &str) -> &'a str {
    said.lines()
        .find(|l| l.contains(mark))
        .unwrap_or_else(|| panic!("no {mark:?} line: {said}"))
}

#[test_id(thjxqf0)]
#[test]
fn a_passing_drills_verdict_names_the_bytes_its_restore_step_read_and_wrote() {
    const MOVED: u64 = 50_000_000;
    let b = Backup::new();
    b.lc_backup(&["run"]);
    b.dolt_does(
        "'backup restore '*",
        &format!("head -c {MOVED} /dev/zero >/dev/null"),
    );
    let said = b.lc_backup(&["drill", "--db", DB]);
    let (read, wrote) = restore_step_io(line_with(&said, "drill ok"));
    if cfg!(target_os = "linux") {
        assert!(read >= MOVED && wrote >= MOVED, "a child's bytes: {said}");
    }
}

#[test_id(tv2drgu)]
#[test]
fn a_restore_by_a_user_dolt_does_not_know_names_the_bytes_its_step_read_and_wrote() {
    let b = Backup::new();
    b.lc_backup(&["run"]);
    std::fs::remove_file(b.w.dir.join("home/.dolt/config_global.json")).unwrap();
    let path = |p: &str| b.w.dir.join(p).display().to_string();
    let (from, into) = (path("bucket"), path("restored"));
    let said = b.lc_backup(&["restore", "--from", &from, "--db", DB, "--into", &into]);
    restore_step_io(line_with(&said, "restore ok"));
}

#[test_id(ty3ov7w)]
#[test]
fn a_drill_failing_after_its_restore_names_the_restore_set_and_the_restore_steps_bytes() {
    let b = Backup::new();
    b.lc_backup(&["run"]);
    b.dolt_does(
        "*--host*'SELECT COUNT(*) FROM `t`'*",
        "printf 'COUNT(*)\\n1\\n'; exit 0",
    );
    let (ok, said) = b.lc_backup_said(&["drill", "--db", DB], &[]);
    assert!(!ok, "{said}");
    let verdict = b.drill_verdict();
    let line = line_with(&verdict, "count t: live 1 != restored 5000");
    names_the_restore_set(line);
    restore_step_io(line);
}

#[test_id(t3qcaqs)]
#[test]
fn a_drill_stopped_after_its_restore_names_the_restore_set_and_the_restore_steps_bytes() {
    let b = Backup::new();
    b.lc_backup(&["run"]);
    // The supervisor's pid is its marks file's suffix; its stop ends this shim with the drill.
    b.dolt_does(
        "*--host*'SHOW FULL TABLES'*",
        &format!(
            "for m in '{}'/.drill-marks.*; do kill -TERM \"${{m##*.}}\"; done; exec tail -f /dev/null",
            b.run_file("lc-backup").display()
        ),
    );
    b.lc_backup(&["drill", "--db", DB]);
    let verdict = b.drill_verdict();
    let line = line_with(&verdict, "stopped by the operator during head check");
    names_the_restore_set(line);
    restore_step_io(line);
}

#[test_id(t3w8lf5)]
#[test]
fn restore_step_bytes_that_cannot_be_read_are_printed_as_unknown() {
    let b = Backup::new();
    b.lc_backup(&["run"]);
    // Ends the shell that reads the counts, before it can.
    b.dolt_does("'backup restore '*", "kill -KILL $PPID; exit 1");
    let (ok, said) = b.lc_backup_said(&["drill", "--db", DB], &[]);
    assert!(!ok, "{said}");
    let verdict = b.drill_verdict();
    let line = line_with(&verdict, "restore of ");
    names_the_restore_set(line);
    assert!(line.contains("s (read ? B, wrote ? B)"), "{line}");
}

fn running(pid: &str) -> bool {
    Command::new("sh")
        .args(["-c", "kill -0 \"$1\"", "sh", pid])
        .status()
        .expect("sh runs")
        .success()
}

/// The stamp's time as the file says it.
fn stamp_of(path: &Path) -> f64 {
    let text = std::fs::read_to_string(path).unwrap();
    text.split_whitespace().next().unwrap().parse().unwrap()
}

/// What one series told, by store (`""` for a series with no store).
fn told(samples: &[Sample], series: &str) -> BTreeMap<String, f64> {
    samples
        .iter()
        .filter(|s| s.name == series)
        .map(|s| (s.label("store").unwrap_or("").to_string(), s.value))
        .collect()
}

fn by_store(pairs: &[(&str, f64)]) -> BTreeMap<String, f64> {
    pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
}

const OK_AT: &str = "spira_backup_ok_at";
const DRILL_AT: &str = "spira_restore_drill_ok_at";
const MAX_AGE: &str = "spira_backup_max_age_seconds";

impl Backup {
    fn declare(&self, key: &str, value: &str) {
        let set = Command::new(testkit::bin_exe("spira-config"))
            .args(["set", &format!("spira.{key}"), value])
            .arg(&self.w.toml)
            .output()
            .expect("spira-config runs");
        assert!(set.status.success(), "{}", text(&set.stderr));
    }

    fn pushes_to(&self, addr: &str) {
        self.declare("metrics_endpoint", addr);
        self.declare("lc_backup_max_age", "1234");
    }

    fn run_file(&self, path: &str) -> std::path::PathBuf {
        self.run.join(path)
    }

    fn drill_ok(&self, store: &str) -> std::path::PathBuf {
        self.run_file(&format!("lc-backup/{store}/drill.ok"))
    }
}

#[test_id(tp2ddrt)]
#[test]
fn a_run_tells_each_stores_last_good_backup_and_passed_drill_with_the_bound() {
    let b = Backup::new();
    let sink = Capture::start();
    b.pushes_to(&sink.addr);
    std::fs::create_dir_all(b.drill_ok(DB).parent().unwrap()).unwrap();
    std::fs::write(b.drill_ok(DB), "1700000000\n").unwrap();
    b.lc_backup(&["run"]);
    let said = sink.samples(0);
    assert_eq!(
        told(&said, OK_AT),
        by_store(&[
            (DB, stamp_of(&b.run_file(&format!("lc-backup.{DB}.ok")))),
            (
                "test-registry",
                stamp_of(&b.run_file("lc-backup.test-registry.ok"))
            ),
        ])
    );
    assert_eq!(told(&said, MAX_AGE), by_store(&[("", 1234.0)]));
    assert_eq!(
        told(&said, DRILL_AT),
        by_store(&[(DB, 1700000000.0), ("control", 0.0)])
    );
}

#[test_id(tgm9d1k)]
#[test]
fn a_registry_that_has_not_changed_is_stamped_again_and_uploaded_once() {
    let b = Backup::new();
    b.lc_backup(&["run"]);
    let stamp = || std::fs::read_to_string(b.run_file("lc-backup.test-registry.ok")).unwrap();
    let key = |s: &str| s.split_whitespace().nth(1).unwrap().to_string();
    let first = stamp();
    std::fs::write(b.run_file("lc-backup.test-registry.ok"), "").unwrap();
    b.lc_backup(&["run"]);
    assert_eq!(key(&stamp()), key(&first));
    let up = std::fs::read_dir(b.w.dir.join("bucket/archive")).unwrap();
    assert_eq!(up.count(), 1);
}

#[test_id(tkhjzr0)]
#[test]
fn a_passing_drill_tells_the_time_it_passed() {
    let b = Backup::new();
    b.declare("lc_store_path", "");
    b.lc_backup(&["run"]);
    let sink = Capture::start();
    b.pushes_to(&sink.addr);
    b.lc_backup(&["drill", "--db", DB]);
    let said = sink.samples(0);
    assert_eq!(
        told(&said, DRILL_AT),
        by_store(&[(DB, stamp_of(&b.drill_ok(DB)))])
    );
    assert_eq!(told(&said, OK_AT), by_store(&[]), "a drill tells drills");
}

#[test_id(tmjg82c)]
#[test]
fn a_run_with_no_server_still_tells_the_last_stamp_or_zero() {
    let b = Backup::unserved(30);
    let sink = Capture::start();
    b.pushes_to(&sink.addr);
    std::fs::write(
        b.run_file(&format!("lc-backup.{DB}.ok")),
        "1700000000 h -\n",
    )
    .unwrap();
    let (ok, said) = b.lc_backup_said(&["run"], &[]);
    assert!(!ok, "{said}");
    let told_ok = told(&sink.samples(0), OK_AT);
    assert_eq!(told_ok.get(DB), Some(&1700000000.0), "{said}");

    std::fs::remove_file(b.run_file(&format!("lc-backup.{DB}.ok"))).unwrap();
    let sink = Capture::start();
    b.pushes_to(&sink.addr);
    let (ok, said) = b.lc_backup_said(&["run"], &[]);
    assert!(!ok, "{said}");
    assert_eq!(told(&sink.samples(0), OK_AT).get(DB), Some(&0.0), "{said}");
}

#[test_id(tkgtncx)]
#[test]
fn a_run_refused_for_want_of_a_destination_still_tells() {
    let b = Backup::unserved(30);
    let sink = Capture::start();
    b.pushes_to(&sink.addr);
    b.declare("lc_backup_url", "");
    let (ok, said) = b.lc_backup_said(&["run"], &[]);
    assert!(!ok, "{said}");
    assert!(said.contains("SPIRA_LC_BACKUP_URL is empty"), "{said}");
    let samples = sink.samples(0);
    assert_eq!(
        told(&samples, OK_AT),
        by_store(&[(DB, 0.0), ("test-registry", 0.0)])
    );
    assert_eq!(told(&samples, MAX_AGE), by_store(&[("", 1234.0)]));
}

#[test_id(tbo5yzx)]
#[test]
fn a_refused_push_changes_no_exit_and_the_next_run_tells_both_series() {
    let b = Backup::new();
    let (_closed, port) = held_port();
    b.pushes_to(&format!("127.0.0.1:{port}"));
    let run = b.lc_backup(&["run"]);
    assert!(run.contains("the push failed"), "{run}");
    let drill = b.lc_backup(&["drill", "--db", DB]);
    assert!(drill.contains("the push failed"), "{drill}");

    let sink = Capture::start();
    b.pushes_to(&sink.addr);
    b.lc_backup(&["run"]);
    let said = sink.samples(0);
    assert!(told(&said, OK_AT)[DB] > 0.0);
    assert_eq!(told(&said, DRILL_AT)[DB], stamp_of(&b.drill_ok(DB)));
}

#[test_id(t161n0s)]
#[test]
fn a_child_left_behind_by_any_program_holds_neither_lock_against_the_next_run() {
    let b = Backup::new();
    let programs = ["dolt", "test-registry", "spira-lc"];
    b.leave_a_child_behind_every(&programs);
    for args in [&["run"][..], &["run"], &["drill", "--db", DB], &["run"]] {
        let (ok, said) = b.lc_backup_said(args, &[("SPIRA_LC_BACKUP_LOCK_WAIT_SECS", "0")]);
        assert!(ok, "lc-backup.sh {args:?}: {said}");
    }
    let left = std::fs::read_to_string(b.w.dir.join("left-behind")).unwrap();
    for program in programs {
        let alive = left.lines().any(|l| {
            l.split_once(' ')
                .is_some_and(|(name, pid)| name == program && running(pid))
        });
        assert!(alive, "no child of {program} is still running: {left}");
    }
}

#[test_id(tl2ldy4)]
#[test]
fn a_drill_passes_beside_an_entry_in_the_run_directory_that_cannot_be_read() {
    let mut b = Backup::unserved(0);
    b.runs_in_a_deep_directory();
    b.declare("lc_store_path", "");
    b.start_server();
    b.lc_backup(&["run"]);
    b.hold_an_unreadable_entry();
    let said = b.lc_backup(&["drill"]);
    let verdict =
        std::fs::read_to_string(b.run_file(&format!("lc-backup/{DB}/drill.verdict"))).unwrap();
    assert!(
        verdict.starts_with(&format!("lc-backup: drill ok — {DB}:")),
        "{verdict}\n{said}"
    );
    assert!(!verdict.contains("live stderr"), "{verdict}");
    assert!(!said.contains("failed to load database names"), "{said}");
}

#[test_id(t5k5ez2)]
#[test]
fn a_run_uploads_and_stamps_beside_an_entry_in_the_run_directory_that_cannot_be_read() {
    let mut b = Backup::unserved(30);
    b.runs_in_a_deep_directory();
    b.start_server();
    b.hold_an_unreadable_entry();
    let said = b.lc_backup(&["run"]);
    assert!(said.contains("lc-backup: uploaded hist"), "{said}");
    assert!(b.stamped(), "{said}");
}
