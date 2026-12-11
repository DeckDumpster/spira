//! `lc-backup.sh` as an operator runs it, on a real dolt database: the restore drill moves the
//! bytes the data needs, whatever churn the database has been through.

use crate::{home, text, World};
use std::path::Path;
use std::process::Command;

const DB: &str = "hist";
const CHURN_ROUNDS: usize = 8;

struct Backup {
    w: World,
}

impl Backup {
    fn new() -> Backup {
        let w = World::new(&[]);
        let d = |p: &str| w.dir.join(p).display().to_string();
        let declared = [
            ("lc_backup_url", format!("file://{}", d("bucket"))),
            ("lc_backup_db", DB.to_string()),
            ("lc_backup_allow_local", "true".to_string()),
            ("lc_backup_sync_dir", d("sync")),
            ("lc_backup_drill_dir", d("scratch")),
            ("lc_backup_drill_wait_secs", "30".to_string()),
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
        for name in ["spira-lc", "spira-config"] {
            std::os::unix::fs::symlink(testkit::bin_exe(name), bin.join(name)).unwrap();
        }
        testkit::write_exe(
            bin.join("test-registry"),
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do [ \"$1\" = --out ] && : > \"$2\"; shift; done\n",
        );
        std::fs::create_dir_all(w.dir.join("data").join(DB)).unwrap();
        let b = Backup { w };
        b.dolt(&["config", "--global", "--add", "user.name", "fixture"]);
        b.dolt(&[
            "config",
            "--global",
            "--add",
            "user.email",
            "fixture@example.invalid",
        ]);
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

    fn db_dir(&self) -> std::path::PathBuf {
        self.w.dir.join("data").join(DB)
    }

    fn dolt_in(&self, dir: &Path, args: &[&str]) -> String {
        let out = Command::new("dolt")
            .args(args)
            .current_dir(dir)
            .env_clear()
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
        self.sql(&format!(
            "UPDATE t SET v = repeat(md5(rand()), 4) WHERE id % {share} = {}",
            n % share
        ));
        self.dolt(&["add", "-A"]);
        self.dolt(&["commit", "-m", &format!("day {n}")]);
        let run = self.lc_backup(&["run"]);
        assert!(run.contains("lc-backup: uploaded hist"), "{run}");
    }

    fn lc_backup(&self, args: &[&str]) -> String {
        let out = Command::new("bash")
            .arg(home().join("lc-backup.sh"))
            .args(args)
            .env_clear()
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
            .output()
            .expect("lc-backup.sh runs");
        let said = format!("{}{}", text(&out.stdout), text(&out.stderr));
        assert!(out.status.success(), "lc-backup.sh {args:?}: {said}");
        said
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
