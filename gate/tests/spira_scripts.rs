//! The gate's two helper scripts, run for real under `bash`: each is the subject, so no Rust
//! seam can stand in for it. `spira-config` is a stub answering only `resolve`, because an
//! integration target of this crate is not built with that binary; flock, pgrep, git and
//! python3 are the real ones.

#[macro_use]
extern crate spira_test_id;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use testkit::{git, ChildGuard, TempDir};

fn sys_path() -> String {
    format!("{}:{}", system_paths::USR_BIN, system_paths::BIN)
}

fn spira() -> PathBuf {
    testkit::manifest_dir()
        .join("../spira")
        .canonicalize()
        .unwrap()
}

const SPIRA_CONFIG: &str = "#!/bin/bash\ncase \"$1\" in resolve) cat \"$STUB_RESOLVED\" ;; env-bootstrap) ;; *) exit 1 ;; esac\n";

struct Rig {
    dir: TempDir,
    toml: PathBuf,
}

impl Rig {
    fn new(declare: &[(&str, &str)]) -> Rig {
        let dir = TempDir::new("gate-scripts");
        let run = dir.join("run").display().to_string();
        let declare: Vec<(&str, &str)> = declare
            .iter()
            .copied()
            .chain([("SPIRA_RUN", run.as_str())])
            .collect();
        let toml = spira_config::process::fixture_toml(&dir, &declare);
        let doc = spira_config::validate(&std::fs::read_to_string(&toml).unwrap()).unwrap();
        let home = spira();
        let env: BTreeMap<String, String> =
            [("HOME".to_string(), dir.display().to_string())].into();
        let resolved = spira_config::resolve::resolve(spira_config::resolve::ResolveInput {
            env: &env,
            home: &home,
            repo: home.parent().unwrap(),
            toml: Some(&doc),
            conf_d: &home.join("conf.d"),
        })
        .unwrap_or_else(|_| panic!("the fixture config resolves"));
        std::fs::write(dir.join("resolved.sh"), resolved.to_sh_all()).unwrap();
        std::fs::create_dir(dir.join("bin")).unwrap();
        testkit::write_exe(dir.join("bin/spira-config"), SPIRA_CONFIG);
        Rig { dir, toml }
    }

    fn script(&self, name: &str, args: &[&str], env: &[(&str, &Path)]) -> String {
        self.script_rc(name, args, env).1
    }

    fn script_rc(&self, name: &str, args: &[&str], env: &[(&str, &Path)]) -> (i32, String) {
        let o = self.command(name, args, env).output().unwrap();
        (
            o.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        )
    }

    fn command(&self, name: &str, args: &[&str], env: &[(&str, &Path)]) -> Command {
        let mut c = Command::new("bash");
        c.arg(spira().join(name)).args(args).env_clear();
        c.env(
            "PATH",
            format!("{}:{}", self.dir.join("bin").display(), sys_path()),
        )
        .env("HOME", &*self.dir)
        .env("SPIRA_TOML", &self.toml)
        .env("STUB_RESOLVED", self.dir.join("resolved.sh"))
        .env("GIT_CONFIG_GLOBAL", system_paths::DEV_NULL)
        .env("GIT_CONFIG_NOSYSTEM", "1");
        for (k, v) in env {
            c.env(k, v);
        }
        c
    }
}

/// A process in a group of its own holding an exclusive flock on `lock`, returned once it has
/// said so through a fifo: the lock is taken before the test looks.
fn hold(dir: &Path, lock: &Path) -> ChildGuard {
    let fifo = dir.join(format!(
        "{}.up",
        lock.file_name().unwrap().to_string_lossy()
    ));
    let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: a plain mkfifo(3) on a path this test just built.
    assert_eq!(
        unsafe { libc::mkfifo(path.as_ptr(), 0o600) },
        0,
        "mkfifo {}",
        fifo.display()
    );
    let g = ChildGuard::spawn(
        Command::new("flock")
            .arg("-x")
            .arg(lock)
            .args(["sh", "-c", "echo held > \"$1\"; exec sleep 3600", "sh"])
            .arg(&fifo),
    );
    let mut line = String::new();
    BufReader::new(std::fs::File::open(&fifo).unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "held", "the holder took {}", lock.display());
    g
}

fn age(path: &Path, secs: u64) {
    let then = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    std::fs::File::open(path)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

const TWO_HOURS: u64 = 7200;

// covers: UC-gate-verdict-20
#[test_id(tnubg8o)]
#[test]
fn gate_sweep_removes_old_gate_trees_and_orphaned_batch_homes_but_keeps_a_held_or_young_one() {
    let rig = Rig::new(&[]);
    let (repo, wt) = (rig.dir.join("repo"), rig.dir.join("run/worktree"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&wt).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let tree = |name: &str, old: bool| {
        let p = wt.join(name);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                p.to_str().unwrap(),
                "HEAD",
            ],
        );
        if old {
            age(&p, TWO_HOURS);
        }
        p
    };
    let stale = tree(".gate.repo.stale", true);
    let young = tree(".gate.repo.young", false);
    let locked = tree(".gate.repo.locked", true);
    let other = tree(".gate.repository", true);
    let _holder = hold(
        &rig.dir,
        &PathBuf::from(format!("{}.lock", locked.display())),
    );

    let homes = rig.dir.join("homes");
    std::fs::create_dir(&homes).unwrap();
    let home = |name: &str, old: bool| {
        let p = homes.join(name);
        std::fs::create_dir(&p).unwrap();
        if old {
            age(&p, TWO_HOURS);
        }
        p
    };
    let (orphan, live, fresh) = (
        home("spira-batch-orphan", true),
        home("spira-batch-live", true),
        home("spira-batch-fresh", false),
    );
    let ps = rig.dir.join("podman-ps");
    std::fs::write(&ps, "spira-batch-live\n").unwrap();

    let out = rig.script(
        "gate-sweep.sh",
        &[repo.to_str().unwrap(), "3600"],
        &[
            ("SPIRA_BATCH_HOME_GLOB", &homes.join("spira-batch-*")),
            ("SPIRA_PODMAN_PS_FILE", &ps),
        ],
    );

    assert!(!stale.exists(), "an old gate tree is removed: {out}");
    assert!(
        !git(&repo, &["worktree", "list", "--porcelain"]).contains(".gate.repo.stale"),
        "and deregistered"
    );
    assert!(
        young.exists() && locked.exists() && other.exists(),
        "young, held and another repo's trees stay: {out}"
    );
    assert!(
        out.contains(&format!(
            "skipping {} — gate lock is held",
            locked.display()
        )),
        "{out}"
    );
    assert!(
        !orphan.exists(),
        "a batch home with no container is removed: {out}"
    );
    assert!(
        live.exists() && fresh.exists(),
        "a home with a live container, or a young one, stays: {out}"
    );
}

const WINDOW: u64 = 7200;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn utc(secs: u64) -> String {
    let (days, rem) = (secs / 86400, secs % 86400);
    let z = days as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// yield.sh is copied beside a `lib.sh` that only names the run directory: configuration
/// resolution is a hundred milliseconds a call, and nothing here reads a configured value.
struct Yield {
    script: PathBuf,
    dir: PathBuf,
    log: PathBuf,
}

impl Yield {
    fn new(root: &Path, name: &str) -> Yield {
        let sh = root.join(format!("{name}-sh"));
        std::fs::create_dir_all(&sh).unwrap();
        std::fs::copy(spira().join("yield.sh"), sh.join("yield.sh")).unwrap();
        std::fs::write(sh.join("lib.sh"), "SPIRA_RUN=${SPIRA_RUN:-/nonexistent}\n").unwrap();
        Yield {
            script: sh.join("yield.sh"),
            dir: root.join(format!("{name}-yield")),
            log: root.join("gate.log"),
        }
    }

    fn run(&self, args: &[&str]) -> (i32, String) {
        let o = Command::new("bash")
            .arg(&self.script)
            .args(args)
            .env_clear()
            .env("PATH", sys_path())
            .env("SPIRA_YIELD", &self.dir)
            .env("SPIRA_GATE_LOG", &self.log)
            .env("SPIRA_YIELD_WINDOW", WINDOW.to_string())
            .output()
            .unwrap();
        (
            o.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        )
    }

    fn report(&self, args: &[&str]) -> BTreeMap<String, String> {
        let mut a = vec!["report"];
        a.extend(args);
        self.run(&a)
            .1
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn meter(&self, rows: &[(u64, &str, u64, u64, &str, &str)]) {
        let text: String = rows
            .iter()
            .map(|(ago, branch, waited, ran, rc, note)| {
                format!(
                    "{} repo {branch} waited={waited}s ran={ran}s rc={rc} {note}\n",
                    utc(now() - ago)
                )
            })
            .collect();
        std::fs::write(&self.log, text).unwrap();
    }
}

// covers: UC-gate-verdict-22
#[test_id(ty4a5py)]
#[test]
fn yield_records_one_red_per_tree_infers_a_defect_from_a_later_pass_and_files_a_base_fault_as_a_gate_fault(
) {
    let root = TempDir::new("yield");
    let y = Yield::new(&root, "main");
    y.run(&[
        "record",
        "repo",
        "spira/sp-guilty",
        "1",
        "branch-red",
        "tree1",
        "test-guilty.sh",
    ]);
    y.run(&[
        "record",
        "repo",
        "spira/sp-guilty",
        "1",
        "branch-red",
        "tree1",
        "test-guilty.sh",
    ]);
    let rec = std::fs::read_to_string(
        std::fs::read_dir(&y.dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    for want in [
        "branch=spira/sp-guilty",
        "bead=sp-guilty",
        "suite=test-guilty.sh",
        "tree=tree1",
        "seen=2",
    ] {
        assert!(rec.contains(want), "{want} in {rec}");
    }
    let r = y.report(&[]);
    assert_eq!(
        (r["YIELD_REDS"].as_str(), r["YIELD_UNKNOWN"].as_str()),
        ("1", "1"),
        "gating one tree twice is one red: {r:?}"
    );

    y.run(&["pass", "repo", "spira/sp-guilty", "tree2"]);
    let r = y.report(&[]);
    assert_eq!(
        (
            r["YIELD_DEFECT"].as_str(),
            r["YIELD_DEFECT_INFERRED"].as_str(),
            r["YIELD_UNKNOWN"].as_str()
        ),
        ("1", "1", "0"),
        "a red whose tree changed then passed: {r:?}"
    );

    y.run(&[
        "record",
        "repo",
        "spira/sp-base",
        "76",
        "base-red",
        "-",
        "test-boxreader.sh",
    ]);
    let r = y.report(&[]);
    assert_eq!(
        (r["YIELD_FAULT"].as_str(), r["YIELD_TOP_FAULT"].as_str()),
        ("1", "test-boxreader.sh x1"),
        "BASE_FAIL lands as a gate fault: {r:?}"
    );
}

// covers: UC-gate-verdict-23
#[test_id(tiz0rt8)]
#[test]
fn yield_reports_an_absent_record_as_unknown_and_classifies_what_the_gate_and_a_person_say() {
    let root = TempDir::new("yield");
    let y = Yield::new(&root, "main");
    let r = y.report(&[]);
    assert_eq!(
        (
            r["YIELD_REDS"].as_str(),
            r["YIELD_FAULT"].as_str(),
            r["YIELD_UNKNOWN"].as_str()
        ),
        ("?", "?", "?"),
        "{r:?}"
    );
    assert_eq!(
        (
            r["YIELD_RECORDER"].as_str(),
            r["YIELD_SOLO_MED"].as_str(),
            r["YIELD_CONC_MAX"].as_str()
        ),
        ("?", "?", "?")
    );
    assert_eq!(
        r["YIELD_WINDOW"],
        WINDOW.to_string(),
        "the configured window is the one reported"
    );

    y.run(&[
        "record",
        "repo",
        "spira/sp-guilty",
        "1",
        "branch-red",
        "tree1",
        "test-guilty.sh",
    ]);
    y.run(&["pass", "repo", "spira/sp-guilty", "tree2"]);
    assert_eq!(
        y.run(&[
            "classify",
            "spira/sp-guilty",
            "GATE_FAULT",
            "the suite read the box"
        ])
        .0,
        0
    );
    let r = y.report(&[]);
    assert_eq!(
        (
            r["YIELD_DEFECT"].as_str(),
            r["YIELD_FAULT"].as_str(),
            r["YIELD_DEFECT_INFERRED"].as_str()
        ),
        ("0", "1", "0"),
        "a stated verdict replaces the inferred one: {r:?}"
    );
    assert!(y.run(&["list"]).1.contains("the suite read the box"));
    assert_eq!(
        y.run(&["classify", "spira/sp-nosuch", "DEFECT"]).0,
        1,
        "an unknown branch is refused"
    );
    assert_eq!(
        y.run(&["classify", "spira/sp-guilty", "NOT_A_VERDICT"]).0,
        1,
        "an invalid verdict is refused"
    );

    let ancient = now() - WINDOW * 3;
    std::fs::write(
        y.dir.join("repo.spira_sp-ancient.-.branch-red"),
        format!("at={ancient}\nlast={ancient}\nseen=1\nrepo=repo\nbranch=spira/sp-ancient\nbead=sp-ancient\ntree=-\noutcome=FAIL\nreason=branch-red\nsuite=-\nverdict=UNKNOWN\nby=\nwhy=\n"),
    )
    .unwrap();
    assert_eq!(
        y.report(&[])["YIELD_REDS"],
        "1",
        "a red older than the window is not counted"
    );
    let wide = (WINDOW * 4).to_string();
    assert_eq!(
        y.report(&["--window", &wide])["YIELD_REDS"],
        "2",
        "a wide enough window finds it"
    );

    y.meter(&[
        (300, "spira/sp-x", 0, 100, "0", "pass"),
        (310, "spira/sp-y", 0, 40, "0", "pass"),
        (40, "spira/sp-z", 0, 60, "0", "pass"),
        (30, "spira/sp-c", 0, 0, "0", "cached"),
    ]);
    let r = y.report(&[]);
    let cost = |k: &str| r[k].as_str();
    assert_eq!(
        (cost("YIELD_SOLO_N"), cost("YIELD_SOLO_MED")),
        ("1", "60"),
        "a cached pass is no cost: {r:?}"
    );
    assert_eq!(
        (cost("YIELD_CONC_N"), cost("YIELD_CONC_MAX")),
        ("2", "100"),
        "overlapping runs are contended: {r:?}"
    );
    std::fs::remove_file(&y.log).unwrap();
    let r = y.report(&[]);
    assert_eq!(
        (r["YIELD_SOLO_MED"].as_str(), r["YIELD_CONC_MAX"].as_str()),
        ("?", "?"),
        "a missing log is not zero seconds"
    );

    let silent = Yield::new(&root, "silent");
    std::fs::create_dir(&silent.dir).unwrap();
    silent.meter(&[(200, "spira/sp-q", 0, 90, "1", "branch-red")]);
    let r = silent.report(&[]);
    assert_eq!(
        (
            r["YIELD_RECORDER"].as_str(),
            r["YIELD_REDS"].as_str(),
            r["YIELD_FAULT"].as_str()
        ),
        ("silent", "?", "?"),
        "{r:?}"
    );
    assert!(silent
        .run(&["show"])
        .1
        .contains("THE RECORDER IS NOT RUNNING"));
    assert_eq!(
        y.report(&[])["YIELD_RECORDER"],
        "ok",
        "a record holding reds is not withheld by the same log"
    );
}

#[test_id(t2hdmib)]
#[test]
fn the_in_process_yield_report_gives_the_keys_and_values_the_script_prints() {
    let root = TempDir::new("yield-parity");
    let y = Yield::new(&root, "parity");
    let same = |what: &str| {
        let script = y.report(&[]);
        let native: BTreeMap<String, String> =
            strand::yield_report::report(&y.dir, &y.log, WINDOW, now())
                .into_iter()
                .collect();
        assert_eq!(native, script, "{what}");
        script
    };
    assert_eq!(same("no record and no log")["YIELD_RECORDER"], "?");
    y.meter(&[]);
    assert_eq!(same("no record, an empty log")["YIELD_RECORDER"], "absent");
    y.meter(&[(200, "spira/sp-q", 0, 90, "1", "branch-red")]);
    assert_eq!(
        same("no record, a red in the log")["YIELD_RECORDER"],
        "silent"
    );
    std::fs::create_dir(&y.dir).unwrap();
    assert_eq!(same("an empty record, a red in the log")["YIELD_REDS"], "?");

    let record = |name: &str, ago: u64, fields: &str| {
        std::fs::write(y.dir.join(name), format!("at={}\n{fields}", now() - ago)).unwrap()
    };
    record("stated", 100, "verdict=DEFECT\nby=stated\n");
    record(
        "inferred",
        100,
        "verdict=DEFECT\nby=auto:changed-then-passed\n",
    );
    record(
        "by-suite-1",
        100,
        "reason=base-red\nsuite=test-box.sh\nverdict=GATE_FAULT\n",
    );
    record(
        "by-suite-2",
        100,
        "reason=base-red\nsuite=test-box.sh\nverdict=GATE_FAULT\n",
    );
    record(
        "by-reason",
        100,
        "reason=deadline\nsuite=-\nverdict=GATE_FAULT\n",
    );
    record("no-verdict", 100, "reason=branch-red\n");
    record("empty-verdict", 100, "verdict=\n");
    record("torn", 100, "verdict=DEFECT");
    record("aged", WINDOW * 3, "verdict=DEFECT\n");
    record(".hidden", 100, "verdict=DEFECT\n");
    std::fs::write(y.dir.join("no-time"), "verdict=DEFECT\n").unwrap();
    y.meter(&[
        (300, "spira/sp-x", 0, 100, "0", "pass"),
        (310, "spira/sp-y", 5, 35, "1", "branch-red"),
        (900, "spira/sp-w", 2, 20, "0", ""),
        (40, "spira/sp-z", 0, 60, "76", "base-red trailing=field"),
        (30, "spira/sp-c", 0, 0, "0", "cached tree=abc"),
        (WINDOW * 3, "spira/sp-old", 0, 999, "1", "branch-red"),
    ]);
    let mut log = std::fs::read_to_string(&y.log).unwrap();
    log.push_str(&format!(
        "{} other spira/sp-o waited=0s ran=7s rc=0\n{} repo spira/sp-torn waited=3s\nnot a row\n",
        utc(now() - 300),
        utc(now() - 20)
    ));
    std::fs::write(&y.log, log).unwrap();
    let full = same("records and a log of every kind");
    assert_eq!(
        (
            full["YIELD_REDS"].as_str(),
            full["YIELD_TOP_FAULT"].as_str(),
            full["YIELD_CONC_N"].as_str()
        ),
        ("8", "test-box.sh x2", "2"),
        "{full:?}"
    );

    std::fs::remove_file(&y.log).unwrap();
    assert_eq!(same("records and no log")["YIELD_RECORDER"], "?");
}

#[test_id(ts09cb2)]
#[test]
fn suite_coverage_json_files_each_rust_cover_under_its_own_source_path_at_the_tree_and_at_a_ref() {
    let t = TempDir::new("gate-scripts-coverage");
    std::fs::create_dir_all(t.join("spira")).unwrap();
    std::fs::create_dir_all(t.join("a/src")).unwrap();
    std::fs::copy(
        spira().join("suite-coverage-json.sh"),
        t.join("spira/suite-coverage-json.sh"),
    )
    .unwrap();
    std::fs::write(t.join("a/src/lib.rs"), "// covers: UC-planted-01\n").unwrap();
    git(&t, &["init", "-q", "-b", "main"]);
    git(&t, &["add", "-A"]);
    git(&t, &["commit", "-q", "-m", "base"]);
    for args in [&[][..], &["--ref", "main"][..]] {
        let o = Command::new("bash")
            .arg(t.join("spira/suite-coverage-json.sh"))
            .args(args)
            .env_clear()
            .env("PATH", sys_path())
            .env("HOME", &*t)
            .env("GIT_CONFIG_GLOBAL", system_paths::DEV_NULL)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&o.stdout),
            "[{\"path\":\"a/src/lib.rs\",\"tier\":\"T0\",\"covers\":[\"UC-planted-01\"]}]\n",
            "{args:?}"
        );
    }
}

const STUB_PODMAN: &str = r#"#!/bin/bash
d="$STUB_PODMAN"; echo "$*" >> "$d/calls"
last="${@: -1}"
case "$1" in
run)
    while [ $# -gt 0 ]; do [ "$1" = --name ] && n="$2"; shift; done
    printf '%s' "$STUB_LOG_TEXT" > "$d/held/$n"
    [ -n "${STUB_UP:-}" ] && echo up > "$STUB_UP"
    echo id ;;
logs) cat "$d/held/$last" ;;
inspect) [ -e "$d/held/$last" ] && echo true || exit 1 ;;
exec) exit 0 ;;
ps) ls "$d/held" ;;
rm)
    fast=0; prev=""
    for a in "$@"; do [ "$prev" = -t ] && [ "$a" = 0 ] && fast=1; prev="$a"; done
    [ -n "${STUB_SLOW_STOP:-}" ] && [ "$fast" = 0 ] && exec sleep 8
    rm -f "$d/held/$last" ;;
esac
"#;

const STUB_GATE: &str = "#!/bin/bash\ninput=\"$(cat)\"\ncase \"$input\" in *level=error*) exit 1 ;; *READY*) exit 0 ;; *) exit 3 ;; esac\n";

struct Load {
    rig: Rig,
    tree: PathBuf,
    podman: PathBuf,
}

impl Load {
    fn new() -> Load {
        let rig = Rig::new(&[]);
        let tree = rig.dir.join("tree");
        std::fs::create_dir_all(tree.join("spira/metrics/grafana/provisioning")).unwrap();
        std::fs::create_dir_all(tree.join("spira/metrics/grafana/dashboards")).unwrap();
        std::fs::write(tree.join("spira/metrics/grafana/provisioning/a.yaml"), "a").unwrap();
        std::fs::write(tree.join("spira/metrics/grafana/dashboards/b.json"), "b").unwrap();
        std::fs::write(
            tree.join("spira/metrics/stack.env"),
            "GRAFANA_IMAGE=img\nVL_PLUGIN=plug\n",
        )
        .unwrap();
        let podman = rig.dir.join("podman-state");
        std::fs::create_dir_all(podman.join("held")).unwrap();
        testkit::write_exe(rig.dir.join("bin/podman"), STUB_PODMAN);
        testkit::write_exe(rig.dir.join("gate-stub"), STUB_GATE);
        Load { rig, tree, podman }
    }

    fn command(&self, extra: &[&str], log: &str, slow_stop: bool, up: Option<&Path>) -> Command {
        let (tree, gate) = (
            self.tree.display().to_string(),
            self.rig.dir.join("gate-stub").display().to_string(),
        );
        let mut args = vec!["--force", "--tree", &tree, "--gate-bin", &gate];
        args.extend_from_slice(extra);
        let mut c = self
            .rig
            .command("grafana-load.sh", &args, &[("STUB_PODMAN", &self.podman)]);
        c.env("STUB_LOG_TEXT", log);
        if slow_stop {
            c.env("STUB_SLOW_STOP", "1");
        }
        if let Some(up) = up {
            c.env("STUB_UP", up);
        }
        c
    }

    fn held(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.podman.join("held"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn fifo(&self, name: &str) -> PathBuf {
        let fifo = self.rig.dir.join(name);
        let path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a plain mkfifo(3) on a path this test just built.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        fifo
    }

    /// A run left waiting on a Grafana that never finishes, returned once its container is up.
    fn waiting(&self, fifo: &Path) -> std::process::Child {
        #[allow(
            clippy::disallowed_methods,
            reason = "test scaffolding: no scheduler task starts it"
        )]
        let child = self
            .command(&["--timeout", "60"], "", false, Some(fifo))
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(std::fs::File::open(fifo).unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "up");
        child
    }

    fn run(&self, extra: &[&str], log: &str, slow_stop: bool) -> (i32, String) {
        let o = self.command(extra, log, slow_stop, None).output().unwrap();
        (
            o.status.code().unwrap_or(-1),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        )
    }

    fn sweep(&self) -> String {
        let repo = self.rig.dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        let (_, out) = {
            let o = self
                .rig
                .command(
                    "gate-sweep.sh",
                    &[repo.to_str().unwrap()],
                    &[("STUB_PODMAN", &self.podman)],
                )
                .output()
                .unwrap();
            (0, String::from_utf8_lossy(&o.stderr).into_owned())
        };
        out
    }
}

fn signal(child: &std::process::Child, sig: i32) {
    // SAFETY: kill(2) on a child this test spawned and has not yet waited for.
    assert_eq!(unsafe { libc::kill(child.id() as i32, sig) }, 0);
}

#[test_id(tnqsg33)]
#[test]
fn grafana_load_removes_its_container_when_grafana_is_green_red_never_finishes_or_is_slow_to_stop()
{
    let l = Load::new();
    let (rc, out) = l.run(&[], "READY", false);
    assert_eq!((rc, l.held()), (0, vec![]), "green: {out}");
    assert!(out.contains("fence: grafana-load checked 2 files"), "{out}");
    let (rc, out) = l.run(&[], "level=error boom", false);
    assert_eq!((rc, l.held()), (1, vec![]), "red: {out}");
    let (rc, out) = l.run(&["--timeout", "1"], "", false);
    assert_eq!((rc, l.held()), (1, vec![]), "never finishing: {out}");
    let (rc, out) = l.run(&[], "READY", true);
    assert_eq!(
        (rc, l.held()),
        (0, vec![]),
        "a stop that outlasts 5s: {out}"
    );
}

#[test_id(tnffrkv)]
#[test]
fn grafana_load_reports_what_podman_answered_when_it_cannot_remove_its_container() {
    let l = Load::new();
    testkit::write_exe(
        l.rig.dir.join("bin/podman"),
        &STUB_PODMAN.replace(
            "rm -f \"$d/held/$last\" ;;",
            "echo 'no such container state' >&2; exit 125 ;;",
        ),
    );
    let (_, out) = l.run(&[], "READY", false);
    assert!(
        out.contains("could not remove spira-grafana-load-")
            && out.contains("no such container state"),
        "{out}"
    );
}

#[test_id(toj6apy)]
#[test]
fn grafana_load_removes_its_container_when_the_step_is_sent_sigterm_mid_wait() {
    let l = Load::new();
    let mut child = l.waiting(&l.fifo("up"));
    assert_eq!(l.held().len(), 1);
    signal(&child, libc::SIGTERM);
    assert_eq!(child.wait().unwrap().code(), Some(130));
    assert_eq!(l.held(), Vec::<String>::new());
}

#[test_id(tnrxrwc)]
#[test]
fn a_sigkilled_grafana_load_step_leaves_no_container_once_the_gate_sweeps_at_the_end_of_its_run() {
    let l = Load::new();
    let mut child = l.waiting(&l.fifo("up"));
    signal(&child, libc::SIGKILL);
    child.wait().unwrap();
    assert_eq!(l.held().len(), 1, "a SIGKILL runs no trap");
    let out = l.sweep();
    assert_eq!(l.held(), Vec::<String>::new(), "{out}");
}

#[test_id(ttqi5n2)]
#[test]
fn a_concurrent_grafana_load_run_keeps_its_container_through_another_runs_cleanup_and_sweep() {
    let l = Load::new();
    let mut live = l.waiting(&l.fifo("up"));
    let (rc, out) = l.run(&[], "READY", false);
    assert_eq!(rc, 0, "{out}");
    let out = l.sweep();
    assert_eq!(
        l.held(),
        vec![format!("spira-grafana-load-{}", live.id())],
        "{out}"
    );
    signal(&live, libc::SIGTERM);
    live.wait().unwrap();
}

#[test_id(tl441mu)]
#[test]
fn grafana_load_skips_without_starting_a_container_when_the_diff_touches_no_grafana_input() {
    let l = Load::new();
    git(&l.tree, &["init", "-q", "-b", "main"]);
    git(&l.tree, &["add", "-A"]);
    git(
        &l.tree,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );
    let tree = l.tree.display().to_string();
    let (rc, out) = l.rig.script_rc(
        "grafana-load.sh",
        &["--base", "HEAD", "--tree", &tree],
        &[("STUB_PODMAN", &l.podman)],
    );
    assert_eq!(rc, 0, "{out}");
    assert!(
        out.contains("fence: grafana-load checked 2 files (0 touched, Grafana not started)"),
        "{out}"
    );
    assert!(!l.podman.join("calls").exists(), "podman was never called");
}

/// The gate's own call of the recorder, against a broker of its own.
#[test_id(ti0o8d1)]
#[test]
fn the_gates_yield_call_publishes_each_change_to_its_record_retained() {
    let root = TempDir::new("yield-topic");
    let broker = testkit::broker::Broker::up();
    let y = Yield::new(&root, "topic");
    let run = root.path().join("run");
    let toml = spira_config::process::fixture_toml(
        root.path(),
        &[
            ("SPIRA_RUN", run.to_str().unwrap()),
            ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
        ],
    );
    let bins = testkit::bin_exe("spira-pub");
    let path = format!("{}:{}", bins.parent().unwrap().display(), sys_path());
    let target = root.path().join("target.toml");
    std::fs::write(&target, "[spira]\nid_prefix = \"sp\"\n").unwrap();
    let home = spira_config::resolve::locate_home_for_process().unwrap();
    let _env = testkit::env(&[
        ("PATH", Some(path.as_str())),
        ("SPIRA_TOML", toml.to_str()),
        ("SPIRA_TOML_FILE", target.to_str()),
        ("SPIRA_HOME", home.to_str()),
        ("SPIRA_GATE_BEAD", None),
        ("SPIRA_YIELD", None),
    ]);
    let gate = |args: &[&str]| {
        gate::ports::World::yield_sh(
            &gate::real::Real::new(root.path().into()),
            &y.script,
            run.to_str().unwrap(),
            args,
        )
    };
    let held = || -> Vec<(String, serde_json::Value)> {
        broker
            .retained("gate/+/yield/record")
            .into_iter()
            .map(|(t, v)| (t, serde_json::from_str(&v).unwrap()))
            .collect()
    };

    gate(&["record", "repo", "spira/sp-a", "1", "branch-red", "tree1"]);
    let said = held();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, "gate/repo/yield/record");
    let v = &said[0].1;
    assert_eq!(
        (
            v["branch"].as_str(),
            v["bead"].as_str(),
            v["verdict"].as_str()
        ),
        (Some("spira/sp-a"), Some("sp-a"), Some("UNKNOWN")),
        "{v}"
    );

    gate(&["pass", "repo", "spira/sp-a", "tree2"]);
    assert_eq!(held()[0].1["verdict"].as_str(), Some("DEFECT"));

    gate(&["classify", "spira/sp-a", "GATE_FAULT", "a \"quoted\" why"]);
    assert_eq!(held()[0].1["verdict"].as_str(), Some("GATE_FAULT"));
}
