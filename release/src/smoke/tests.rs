//! `release smoke` and `release smoke-local` against a fake host with a fake clock.

use super::local::{run_local, LocalArgs};
use super::*;
use crate::symbols::tests::verneed_image;
use std::cell::{Cell, RefCell};
use testkit::TempDir;

struct Fake {
    clock: Cell<u64>,
    log: RefCell<Vec<Cmd>>,
    claude: bool,
    /// The directory holding podman, which is on the runner's PATH wherever it is.
    podman_at: Option<String>,
    install_rc: i32,
    install_secs: u64,
    reaches: &'static str,
    commit_on_origin: bool,
    unclaimed: bool,
    sentinel_unit: bool,
    scheduler_fires: bool,
    conf_fails: bool,
    /// What `round-vm driver` says natively, and it and `work` say under the oldest glibc:
    /// (exit, stdout, stderr).
    native_driver: (i32, &'static str, &'static str),
    floor_driver: (i32, &'static str, &'static str),
    floor_work: (i32, &'static str, &'static str),
    image_glibc: &'static str,
    pull_rc: i32,
    /// Whether the item filed second, which runs through the registered executor, gets as far
    /// as its commit on origin; and how many items were filed.
    executor_lands: bool,
    /// Whether the executor kept the record of a session that ran, which a refused `prepare` does not.
    executor_ran: bool,
    filed: Cell<u32>,
    /// What `dwarf box-drill` says: (exit, stdout).
    drill: (i32, &'static str),
}

const EXECUTOR_ITEM: &str = "sp-exec456";
const DRIVER: (i32, &str, &str) = (0, "release=0.1.0\ncontract=abc123\n", "");
const LOADER: &str =
    "round-vm: libc.so.6: weak version `GLIBC_2.39' not found (required by round-vm)\n";

fn said((rc, out, err): (i32, &str, &str)) -> Out {
    Out {
        rc,
        text: format!("{out}{err}"),
        out: out.into(),
    }
}

impl Fake {
    fn new() -> Fake {
        Fake {
            clock: Cell::new(1_000),
            log: RefCell::new(vec![]),
            claude: true,
            podman_at: Some(system_paths::USR_BIN.into()),
            install_rc: 0,
            install_secs: 0,
            reaches: "LANDED",
            commit_on_origin: true,
            unclaimed: false,
            sentinel_unit: false,
            scheduler_fires: true,
            conf_fails: false,
            native_driver: DRIVER,
            floor_driver: DRIVER,
            floor_work: (0, "# work\n", ""),
            image_glibc: "glibc 2.35\n",
            pull_rc: 0,
            executor_lands: true,
            executor_ran: true,
            filed: Cell::new(0),
            drill: (0, "work prime: ran\n"),
        }
    }

    fn lands(&self, id: &str) -> bool {
        if id == EXECUTOR_ITEM {
            self.executor_lands
        } else {
            self.commit_on_origin
        }
    }

    fn history(&self, id: &str) -> String {
        if self.unclaimed {
            return "[]".into();
        }
        let chain = ["WORKING", "SUBMITTED", "CERTIFIED", "LANDED"];
        let reaches = if self.lands(id) {
            self.reaches
        } else {
            "WORKING"
        };
        let upto = chain.iter().position(|s| *s == reaches).unwrap();
        let mut prev = "READY";
        let mut ev = vec![];
        for s in &chain[..=upto] {
            ev.push(format!(
                r#"{{"from_state":"{prev}","to_state":"{s}","applied":"1"}}"#
            ));
            prev = s;
        }
        format!("[{}]", ev.join(","))
    }

    fn answer(&self, c: &Cmd) -> Out {
        let ok = |s: &str| Out::stdout(0, s);
        let args: Vec<&str> = c.args.iter().map(String::as_str).collect();
        match (c.prog.as_str(), args.as_slice()) {
            ("systemctl", ["--user", "is-system-running"]) => ok("running\n"),
            ("systemctl", ["--user", "list-unit-files", g, ..]) if g.starts_with("spira-sentinel") => ok(if self.sentinel_unit { r#"[{"unit_file":"spira-sentinel.service","state":"enabled"}]"# } else { "[]" }),
            ("systemctl", ["--user", "start", "spira-sentinel.service"]) if self.sentinel_unit => Out { rc: 5, text: "Unit failed".into(), out: String::new() },
            ("systemctl", ["--user", "list-unit-files", g, ..]) => ok(if g.contains("-watch") { "[]" } else { r#"[{"unit_file":"spira-runtime.service","state":"enabled"}]"# }),
            ("systemctl", ["--user", "show", _, "-p", props]) if props.contains("Environment") && props.contains("FragmentPath") => {
                ok("ActiveState=failed\nResult=exit-code\nEnvironment=SPIRA_RELEASE=r PATH=r/bin:/usr/bin\nFragmentPath=/u/spira-runtime.service\n")
            }
            ("systemctl", ["--user", "show", ..]) => ok("ActiveState=failed\nResult=exit-code\n"),
            ("systemctl", _) => ok(""),
            ("podman", [.., "getconf", "GNU_LIBC_VERSION"]) => ok(self.image_glibc),
            ("podman", [_, "pull", ..]) => said((self.pull_rc, "", if self.pull_rc == 0 { "" } else { "no route to registry\n" })),
            ("podman", [.., p, "driver"]) if p.ends_with("spira-bin/round-vm") => said(self.floor_driver),
            ("podman", [.., p, "prime"]) if p.ends_with("spira-bin/work") => said(self.floor_work),
            (p, ["driver"]) if p.ends_with("bin/round-vm") => said(self.native_driver),
            (p, ["install-tarball", ..]) if p.ends_with("release") => {
                self.clock.set(self.clock.get() + self.install_secs);
                Out { rc: self.install_rc, text: "install: unit file refused\nstderr line two\n".into(), out: String::new() }
            }
            ("world", ["scheduler-status", "--json"]) => {
                let n = if self.scheduler_fires { self.clock.get() * 1000 } else { 1000 };
                ok(&format!(r#"{{"tasks":[{{"name":"sentinel-call","last_fired_at":{n}}},{{"name":"landing","last_fired_at":{n}}}]}}"#))
            }
            ("world", ["scheduler-state", "sentinel-call"]) => ok(r#"{"refusal":null,"uncalled":{"builder":"the fleet ceiling (2) is full — not calling"}}"#),
            ("bash", ["-c", _, ..]) if self.conf_fails => Out { rc: 1, text: "conf.sh: line 3: boom".into(), out: String::new() },
            ("bash", ["-c", script, ..]) => ok(if script.contains("SPIRA_PLAN_LABEL") { "plan-x" } else { "scope-y" }),
            ("bash", _) => ok(""),
            ("spira-lc", ["content", "create", ..]) => {
                self.filed.set(self.filed.get() + 1);
                ok(&format!("Created issue: {} — smoke\n", if self.filed.get() == 1 { "sp-abc123" } else { EXECUTOR_ITEM }))
            }
            ("spira-lc", ["history", id]) => ok(&self.history(id)),
            ("spira-lc", ["content", "notes", _]) => ok("released-marker\n"),
            ("spira-lc", ["show", _]) if self.unclaimed => ok(r#"{"bead":{"id":"sp-abc123","state":"READY","holder":null,"holds":[]},"claim_view":{"verdict":"blocked","blockers":["sp-zzz"]}}"#),
            ("git", ["-C", _, "rev-parse", "origin/main"]) => ok("sha0\n"),
            ("git", ["-C", _, "log", "--oneline", b]) => ok(&format!("abc {}: probe\n", b.trim_start_matches("spira/"))),
            ("git", ["-C", _, "log", "--format=%s", _]) => ok(&format!(
                "{}{}",
                if self.commit_on_origin { "sp-abc123: probe\n" } else { "" },
                if self.executor_lands { format!("{EXECUTOR_ITEM}: probe\n") } else { String::new() }
            )),
            ("find", [dir, ..]) if dir.ends_with("executor-state/attempts") && args.contains(&"started") => ok(if self.executor_ran { "x/started\n" } else { "" }),
            ("dwarf", ["box-drill", "--stand-in", ..]) => Out::stdout(self.drill.0, self.drill.1),
            _ => ok(""),
        }
    }
}

impl Host for Fake {
    fn run(&self, c: &Cmd) -> Out {
        self.log.borrow_mut().push(c.clone());
        self.clock.set(self.clock.get() + 1);
        self.answer(c)
    }
    fn show(&self, c: &Cmd) -> i32 {
        self.run(c).rc
    }
    fn on_path(&self, prog: &str) -> bool {
        (prog != "claude" || self.claude) && (prog != "podman" || self.podman_at.is_some())
    }
    fn found_on(&self, prog: &str, path: &str) -> bool {
        prog == "podman"
            && path
                .split(':')
                .any(|d| Some(d) == self.podman_at.as_deref())
    }
    fn now(&self) -> u64 {
        self.clock.get()
    }
    fn sleep(&self, secs: u64) {
        self.clock.set(self.clock.get() + secs);
    }
}

fn opts(root: &TempDir) -> Opts {
    std::fs::create_dir_all(root.join("tmp")).unwrap();
    std::fs::write(root.join("a.tar.gz"), "tb").unwrap();
    std::fs::write(root.join("managed-settings.json"), "{}").unwrap();
    let bin = root.join("tmp/releases/current/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("saga-adapter"), "adapter").unwrap();
    for name in ["round-vm", "work"] {
        std::fs::write(bin.join(name), verneed_image(&[("GLIBC_2.35", false)])).unwrap();
    }
    Opts {
        tarball: root.join("a.tar.gz"),
        agent: None,
        executor: None,
        home: root.join("home"),
        xdg_config: root.join("config"),
        tmp: root.join("tmp"),
        release_bin: PathBuf::from("opt/release"),
        base_path: "usr/bin".into(),
        managed_settings: root.join("managed-settings.json"),
    }
}

fn with_executor(root: &TempDir) -> Opts {
    Opts {
        executor: Some(PathBuf::from("built/linux-executor")),
        ..opts(root)
    }
}

fn text(v: &Verdict) -> String {
    v.lines.join("\n")
}

#[test_id(tjyvxzm)]
#[test]
fn the_smoke_runs_the_installer_as_shipped_with_no_flags() {
    let root = TempDir::new("smoke-installer-argv");
    let f = Fake::new();
    run(&f, &opts(&root)).unwrap();
    let log = f.log.borrow();
    let call = log.iter().find(|c| c.prog.ends_with("bin/spira-install"));
    assert_eq!(call.map(|c| c.args.clone()), Some(vec![]));
}

#[test_id(tdffb5z)]
#[test]
fn the_smoke_install_answers_tailscale_false_and_puts_no_tailscale_on_the_inner_path() {
    let root = TempDir::new("smoke-no-tailscale");
    let f = Fake::new();
    run(&f, &opts(&root)).unwrap();
    let answers = std::fs::read_to_string(root.join("tmp/answers")).unwrap();
    assert!(
        answers.lines().any(|l| l == "tailscale = false"),
        "{answers}"
    );
    assert!(
        !local::RUN_SCRIPT.contains("tailscale"),
        "{}",
        local::RUN_SCRIPT
    );
}

// covers: UC-instance-lifecycle-47
#[test_id(t0h78tz)]
#[test]
fn a_run_where_every_step_succeeds_is_pass_and_exits_0() {
    let root = TempDir::new("smoke-pass");
    let f = Fake::new();
    let v = run(&f, &opts(&root)).unwrap();
    assert_eq!((v.fail, v.code()), (0, 0), "{}", text(&v));
    assert!(text(&v).ends_with("verdict: PASS"), "{}", text(&v));
    let create = f
        .log
        .borrow()
        .iter()
        .find(|c| {
            c.args
                .starts_with(&["content".to_string(), "create".to_string()])
        })
        .cloned()
        .unwrap();
    assert!(
        create
            .args
            .contains(&"plan-x,scope-y,repo:smoke-repo".to_string()),
        "{:?}",
        create.args
    );
    assert!(create
        .stdin
        .as_deref()
        .is_some_and(|b| b.contains("## Build")));
    let row = std::fs::read_to_string(spira_config::repos::map_path_at(&root.join("config/spira")))
        .unwrap();
    assert!(
        row.starts_with("smoke-repo | ") && row.contains("| push | origin/main |"),
        "{row}"
    );
}

#[test_id(tsmbx7d)]
#[test]
fn a_box_that_refuses_a_command_fails_acceptance_naming_it_and_its_text() {
    let root = TempDir::new("smoke-drill");
    let f = Fake {
        drill: (
            1,
            "work prime: ran\nwork review: refused: no config registry\n",
        ),
        ..Fake::new()
    };
    let v = run(&f, &opts(&root)).unwrap();
    let t = text(&v);
    assert_eq!((v.fail, v.code()), (1, 1), "{t}");
    assert!(
        t.contains("FAIL  box drill: work review: refused: no config registry"),
        "{t}"
    );
}

#[test_id(trvls19)]
#[test]
fn a_failed_install_fails_with_the_commands_whole_output_and_later_checks_not_reached() {
    let root = TempDir::new("smoke-install");
    let f = Fake {
        install_rc: 3,
        ..Fake::new()
    };
    let v = run(&f, &opts(&root)).unwrap();
    let t = text(&v);
    assert_eq!(v.code(), 1);
    assert!(
        t.contains("FAIL  install-tarball:")
            && t.contains("exit 3")
            && t.contains("install: unit file refused\nstderr line two"),
        "{t}"
    );
    for later in [
        "spira-install",
        "doctor",
        "world",
        "glibc",
        "item filed",
        "claimed",
        "built",
        "gated",
        "landed",
    ] {
        assert!(
            t.contains(&format!("FAIL  {later}: not reached")),
            "{later}: {t}"
        );
    }
    assert!(t.contains("verdict: FAIL"));
}

#[test_id(tj7hr8c)]
#[test]
fn a_wait_past_the_budget_is_fail_not_reached_never_pass() {
    let root = TempDir::new("smoke-budget");
    let f = Fake {
        install_secs: 880,
        reaches: "CERTIFIED",
        ..Fake::new()
    };
    let v = run(&f, &opts(&root)).unwrap();
    let t = text(&v);
    assert_eq!(v.code(), 1, "{t}");
    assert!(
        t.contains("FAIL  landed: not reached — cut at the 900 s budget"),
        "{t}"
    );
    assert!(
        t.contains("spira-lc history sp-abc123"),
        "a cut after the item is filed carries its history: {t}"
    );
    assert!(!t.contains("verdict: PASS"));
}

#[test_id(tax3yzl)]
#[test]
fn a_missing_prerequisite_exits_2_and_names_its_fix() {
    let root = TempDir::new("smoke-prereq");
    let f = Fake {
        claude: false,
        ..Fake::new()
    };
    let missing = run(&f, &opts(&root)).unwrap_err();
    assert_eq!(missing.len(), 1);
    assert!(
        missing[0].contains("claude is not on PATH") && missing[0].contains("install"),
        "{missing:?}"
    );
    assert!(
        f.log.borrow().iter().all(|c| c.prog != "git"),
        "nothing ran before the prerequisites passed"
    );
}

#[test_id(t7juy8c)]
#[test]
fn a_host_without_podman_is_refused_by_name_before_the_install_starts_the_metrics_units() {
    let root = TempDir::new("smoke-prereq-podman");
    let f = Fake {
        podman_at: None,
        ..Fake::new()
    };
    let missing = run(&f, &opts(&root)).unwrap_err();
    assert_eq!(missing.len(), 1);
    assert!(missing[0].contains("podman is not on PATH"), "{missing:?}");
}

#[test_id(t7a5ze3)]
#[test]
fn a_podman_only_the_runners_path_reaches_is_refused_before_the_install() {
    let root = TempDir::new("smoke-prereq-podman-elsewhere");
    let f = Fake {
        podman_at: Some("opt/elsewhere/bin".into()),
        ..Fake::new()
    };
    let missing = run(&f, &opts(&root)).unwrap_err();
    assert_eq!(missing.len(), 1, "{missing:?}");
    for want in ["podman", system_paths::SYSTEM_PATH, "host's packages"] {
        assert!(missing[0].contains(want), "{want}: {missing:?}");
    }
    assert!(
        f.log
            .borrow()
            .iter()
            .all(|c| c.args.first().map(String::as_str) != Some("install-tarball")),
        "the install must not start"
    );
}

#[test_id(tqj8293)]
#[test]
fn a_podman_in_a_system_directory_passes_prerequisites() {
    for dir in [system_paths::USR_BIN, system_paths::USR_LOCAL_BIN] {
        let root = TempDir::new("smoke-prereq-podman-system");
        let f = Fake {
            podman_at: Some(dir.into()),
            ..Fake::new()
        };
        let v = run(&f, &opts(&root)).unwrap();
        assert!(
            text(&v).contains("ok    prerequisites"),
            "{dir}: {}",
            text(&v)
        );
    }
}

#[test_id(t0z6vfk)]
#[test]
fn a_podman_in_any_other_directory_the_release_declares_passes_prerequisites() {
    let root = TempDir::new("smoke-prereq-podman-declared");
    let o = opts(&root);
    for dir in [
        spira_config::spira_env_bin(&o.home.display().to_string()),
        o.home.join(".local/bin").display().to_string(),
        o.home.join(".cargo/bin").display().to_string(),
    ] {
        let f = Fake {
            podman_at: Some(dir.clone()),
            ..Fake::new()
        };
        let v = run(&f, &o).unwrap();
        assert!(
            text(&v).contains("ok    prerequisites"),
            "{dir}: {}",
            text(&v)
        );
    }
}

#[test_id(t7zq62p)]
#[test]
fn landed_needs_the_commit_on_origin_and_landed_in_history() {
    let root = TempDir::new("smoke-landed");
    let f = Fake {
        reaches: "CERTIFIED",
        ..Fake::new()
    };
    let v = run(&f, &opts(&root)).unwrap();
    let t = text(&v);
    assert_eq!(v.code(), 1, "{t}");
    assert!(
        t.contains("FAIL  landed:")
            && t.contains("history misses LANDED")
            && t.contains("spira-lc history sp-abc123"),
        "{t}"
    );
    assert!(t.contains("  ok    gated"), "{t}");

    let f = Fake {
        commit_on_origin: false,
        ..Fake::new()
    };
    let v = run(&f, &opts(&TempDir::new("smoke-landed2"))).unwrap();
    assert!(
        text(&v).contains("FAIL  landed:"),
        "history alone is not landing"
    );
}

#[test_id(tq7k2xm)]
#[test]
fn a_session_step_that_fails_prints_what_the_session_said_and_why_it_was_released() {
    let root = TempDir::new("smoke-said");
    let run_dir = root.join("home/.local/share/spira/run");
    std::fs::create_dir_all(&run_dir).unwrap();
    std::fs::write(run_dir.join("sp-abc123.log"), "agent: I gave up\n").unwrap();
    std::fs::write(run_dir.join("sp-abc123.saga"), "turn_ended-marker\n").unwrap();
    let f = Fake {
        reaches: "WORKING",
        ..Fake::new()
    };
    let t = text(&run(&f, &opts(&root)).unwrap());
    for want in ["agent: I gave up", "turn_ended-marker", "released-marker"] {
        assert!(t.contains(want), "{want}: {t}");
    }
}

struct Local {
    log: RefCell<Vec<String>>,
    smoke_rc: i32,
    dirty: bool,
    host_db_reachable: bool,
    /// What the probe of the container's tools says when one is missing.
    unprovided: Option<&'static str>,
}

impl Host for Local {
    fn run(&self, c: &Cmd) -> Out {
        self.log.borrow_mut().push(c.line());
        match (c.prog.as_str(), c.args.first().map(String::as_str)) {
            ("bash", _) if c.line().contains("build-tarball.sh") => {
                Out::stdout(0, "building\nw/spira-20261201T000000Z.tar.gz\n")
            }
            ("testenv", _) if c.line().contains("nix --version") => match self.unprovided {
                Some(why) => Out::stdout(1, why),
                None => Out::stdout(0, ""),
            },
            ("testenv", _) if c.line().contains("bash -c timeout 3") => {
                Out::stdout(i32::from(self.host_db_reachable), "")
            }
            ("git", _) if c.line().contains("status") => {
                Out::stdout(0, if self.dirty { " M f\n" } else { "" })
            }
            ("bash", _) if c.line().contains("release-order.sh latest") => {
                Out::stdout(0, "spira-0.1.2\n")
            }
            ("git", _) if c.line().contains("rev-parse HEAD") => {
                Out::stdout(0, "0123456789abcdef0123456789abcdef01234567\n")
            }
            _ => Out::stdout(0, ""),
        }
    }
    fn show(&self, c: &Cmd) -> i32 {
        self.log.borrow_mut().push(c.line());
        if c.line().contains("smoke --tarball") {
            self.smoke_rc
        } else {
            0
        }
    }
    fn on_path(&self, _: &str) -> bool {
        false
    }
    fn found_on(&self, _: &str, _: &str) -> bool {
        false
    }
    fn now(&self) -> u64 {
        0
    }
    fn sleep(&self, _: u64) {}
}

fn local_run(h: &Local) -> (u8, Vec<String>) {
    let root = TempDir::new("smoke-local");
    std::fs::write(
        root.join("rust-toolchain.toml"),
        "[toolchain]\nchannel = \"1.90.0\"\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("w")).unwrap();
    let a = LocalArgs {
        tree: root.path().to_path_buf(),
        home_repo: "home".into(),
        work: root.join("w"),
    };
    let recorded = RefCell::new(vec![]);
    let rc = run_local(h, &a, &|sha| {
        recorded.borrow_mut().push(sha.to_string());
        Ok(())
    });
    (rc, recorded.into_inner())
}

#[test_id(tpda2ds)]
#[test]
fn smoke_local_records_the_pass_only_on_exit_0_with_a_clean_tree() {
    let clean = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    assert_eq!(
        local_run(&clean),
        (
            0,
            vec!["0123456789abcdef0123456789abcdef01234567".to_string()]
        )
    );
    for (rc, dirty) in [(0, true), (1, false)] {
        let h = Local {
            log: RefCell::new(vec![]),
            smoke_rc: rc,
            dirty,
            host_db_reachable: false,
            unprovided: None,
        };
        assert_eq!(local_run(&h), (rc as u8, vec![]), "rc {rc} dirty {dirty}");
    }
}

#[test_id(tc2lis4)]
#[test]
fn smoke_local_brings_the_container_down_when_the_run_fails() {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 1,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    local_run(&h);
    let log = h.log.borrow();
    assert!(log.last().unwrap().contains("container down"), "{log:?}");
    assert!(log.iter().any(|l| l.contains("container up")));
}

#[test_id(tacb4p6)]
#[test]
fn the_pure_readers_read_a_real_reply_and_refuse_a_foreign_one() {
    assert_eq!(
        extract_bead_id("warning: x\n✓ Created issue: sp-xxxx — title").as_deref(),
        Some("sp-xxxx")
    );
    assert_eq!(extract_bead_id("error: cannot connect"), None);
    let h = r#"[{"from_state":"READY","to_state":"WORKING","applied":"1"},{"from_state":"WORKING","to_state":"SUBMITTED","applied":"0"}]"#;
    assert_eq!(lifecycle_states(h), vec!["READY", "WORKING"]);
    assert_eq!(
        missing_in_order(&["READY", "LANDED"], &lifecycle_states(h)),
        Some("LANDED")
    );
    assert_eq!(listed_json("warn\n{\"a\":1}").map(|v| v.len()), Some(1));
}

#[test_id(th7w3yo)]
#[test]
fn smoke_local_runs_the_inner_smoke_as_spirauser_under_a_bare_env_and_refuses_a_reachable_host_database(
) {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    local_run(&h);
    let log = h.log.borrow();
    let run = log
        .iter()
        .find(|l| l.contains("smoke --tarball") && l.contains("env -i"))
        .expect("the inner run");
    assert!(
        run.contains("--user spirauser") && run.contains("smoke --tarball"),
        "{run}"
    );
    let at = |what: &str| {
        log.iter()
            .position(|l| l.contains(what))
            .unwrap_or_else(|| panic!("{what}: {log:?}"))
    };
    let built = at("release-files.sh prev-executor");
    assert!(at("release-files.sh make ") < built && built < at("smoke --tarball"));
    let line = &log[built];
    assert!(line.contains("release-files.sh executor --from examples/linux-executor"));
    assert!(line.ends_with(" spira-0.1.2"), "{line}");
    assert!(
        run.contains("--executor \"$4\"") && run.ends_with("/linux-executor"),
        "{run}"
    );

    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: true,
        unprovided: None,
    };
    let (rc, recorded) = local_run(&h);
    let log = h.log.borrow();
    assert_eq!((rc, recorded.len()), (2, 0));
    assert!(
        !log.iter().any(|l| l.contains("env -i")),
        "the inner run must not start"
    );
    assert!(log.last().unwrap().contains("container down"));
}

#[test_id(tliabhw)]
#[test]
fn smoke_local_hands_the_inner_smoke_a_tarball_install_tarball_accepts() {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    local_run(&h);
    let log = h.log.borrow();
    assert!(
        log.iter()
            .any(|l| l.starts_with("make ") && l.ends_with("release-bins")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.contains("build-tarball.sh")
                && l.contains("--target x86_64-unknown-linux-gnu")),
        "{log:?}"
    );
    let tarball_in = |line: &str| {
        line.split_whitespace()
            .find(|w| w.ends_with(".tar.gz"))
            .map(str::to_string)
            .unwrap_or_default()
    };
    let run = log
        .iter()
        .find(|l| l.contains("smoke --tarball") && l.contains("env -i"))
        .expect("the inner run");
    let cp = log
        .iter()
        .find(|l| l.starts_with("podman cp") && l.ends_with(".tar.gz"))
        .expect("the tarball copy");
    let into = tarball_in(cp.rsplit(' ').next().unwrap());
    for path in [tarball_in(run), into] {
        assert_eq!(
            crate::install::release_name_from_tarball(Path::new(&path)),
            Ok("spira-20261201T000000Z".to_string()),
            "{path}"
        );
    }
}

#[test_id(t2gtkj7)]
#[test]
fn smoke_local_gives_the_container_its_own_data_disk_and_removes_it_with_the_container() {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    local_run(&h);
    let log = h.log.borrow();
    assert!(
        log.iter()
            .any(|l| l.contains("container up") && l.contains("--state-volume")),
        "{log:?}"
    );
    assert!(
        log.iter()
            .any(|l| l.contains("chown spirauser:spirauser \"$2\"")
                && l.contains(system_paths::guest::USER_DATA)),
        "{log:?}"
    );
    let downs: Vec<_> = log
        .iter()
        .filter(|l| l.contains("container down"))
        .collect();
    assert!(
        downs.len() >= 2 && downs.iter().all(|l| l.ends_with("--volumes")),
        "{downs:?}"
    );
}

#[test_id(teeckch)]
#[test]
fn smoke_local_asks_for_a_container_that_can_run_containers() {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    local_run(&h);
    let log = h.log.borrow();
    assert!(
        log.iter()
            .any(|l| l.contains("container up") && l.contains("--nested-containers")),
        "{log:?}"
    );
}

#[test_id(ta4kgyj)]
#[test]
fn smoke_local_proves_nix_and_the_declared_container_client_before_the_inner_run() {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: None,
    };
    assert_eq!(local_run(&h).0, 0);
    let log = h.log.borrow();
    let probe = log
        .iter()
        .position(|l| l.contains("nix --version"))
        .expect("the probe");
    let inner = log
        .iter()
        .position(|l| l.contains("smoke --tarball") && l.contains("env -i"))
        .expect("the inner run");
    let line = &log[probe];
    assert!(probe < inner, "{log:?}");
    for want in ["--user spirauser", "env -i", system_paths::SYSTEM_PATH] {
        assert!(line.contains(want), "{want}: {line}");
    }
    let root = TempDir::new("smoke-local-backend");
    run(&Fake::new(), &opts(&root)).unwrap();
    let answers = std::fs::read_to_string(root.join("tmp/answers")).unwrap();
    let backend = answers
        .lines()
        .find_map(|l| l.strip_prefix("container_backend = "))
        .expect("the smoke declares a backend");
    assert!(line.ends_with(backend), "{line}");
}

#[test_id(tp67fjo)]
#[test]
fn smoke_local_fails_at_once_when_the_container_cannot_provide_a_tool() {
    let h = Local {
        log: RefCell::new(vec![]),
        smoke_rc: 0,
        dirty: false,
        host_db_reachable: false,
        unprovided: Some("the container cannot provide nix: not found"),
    };
    let (rc, recorded) = local_run(&h);
    assert_eq!((rc, recorded.len()), (2, 0));
    let log = h.log.borrow();
    assert!(
        !log.iter().any(|l| l.contains("smoke --tarball")),
        "the inner run must not start: {log:?}"
    );
    assert!(log.last().unwrap().contains("container down"));
}

#[test_id(thdevrn)]
#[test]
fn the_filed_item_is_born_ready_in_the_scratch_repo_so_the_loop_can_claim_it() {
    let root = TempDir::new("smoke-ready");
    let f = Fake::new();
    run(&f, &opts(&root)).unwrap();
    let log = f.log.borrow();
    let create = log
        .iter()
        .find(|c| c.args.first().map(String::as_str) == Some("create-bead"))
        .expect("create-bead ran");
    assert_eq!(
        &create.args[2..],
        ["--repo", "smoke-repo", "--ready"],
        "{:?}",
        create.args
    );
}

#[test_id(t1g2rik)]
#[test]
fn an_item_never_claimed_fails_naming_its_state_claim_view_and_the_schedulers_answer() {
    let root = TempDir::new("smoke-unclaimed");
    let f = Fake {
        unclaimed: true,
        ..Fake::new()
    };
    let v = run(&f, &opts(&root)).unwrap();
    let t = text(&v);
    let claimed = t.split("FAIL  built").next().unwrap();
    assert!(claimed.contains("FAIL  claimed:"), "{t}");
    for want in [
        "READY",
        "blocked",
        "sp-zzz",
        "\"tasks\"",
        "world scheduler-status --json",
        "kick sentinel-call",
        "world scheduler-state sentinel-call",
        "the fleet ceiling (2) is full",
    ] {
        assert!(claimed.contains(want), "{want}: {t}");
    }
    assert!(t.contains("saw [READY]") && !t.contains("saw []"), "{t}");
}

#[test_id(ttgb8wq)]
#[test]
fn a_kick_whose_unit_fails_to_start_is_named_in_the_fail_line() {
    let root = TempDir::new("smoke-kick");
    let f = Fake {
        unclaimed: true,
        sentinel_unit: true,
        scheduler_fires: false,
        ..Fake::new()
    };
    let t = text(&run(&f, &opts(&root)).unwrap());
    let claimed = t.split("FAIL  built").next().unwrap();
    for want in [
        "spira-sentinel.service",
        "exit 5",
        "Unit failed",
        "sentinel-call did not fire",
        "ActiveState=failed Result=exit-code",
        "PATH=r/bin:/usr/bin",
        "FragmentPath=/u/spira-runtime.service",
    ] {
        assert!(claimed.contains(want), "{want}: {t}");
    }
}

#[test_id(tsznqug)]
#[test]
fn a_label_that_does_not_resolve_fails_item_filed_with_conf_shs_stderr() {
    let root = TempDir::new("smoke-conf");
    let f = Fake {
        conf_fails: true,
        ..Fake::new()
    };
    let t = text(&run(&f, &opts(&root)).unwrap());
    let line = t
        .split("FAIL  item filed:")
        .nth(1)
        .expect(&t)
        .split("FAIL  claimed")
        .next()
        .unwrap();
    assert!(line.contains("boom"), "{t}");
}

#[test_id(tpcbpwp)]
#[test]
fn a_cut_at_the_budget_carries_the_same_record_as_a_timed_out_wait() {
    let root = TempDir::new("smoke-cut");
    let f = Fake {
        unclaimed: true,
        install_secs: 700,
        scheduler_fires: false,
        ..Fake::new()
    };
    let t = text(&run(&f, &opts(&root)).unwrap());
    assert!(t.contains("not reached — cut at the 900 s budget"), "{t}");
    for want in [
        "READY",
        "blocked",
        "sp-zzz",
        "\"tasks\"",
        "kick sentinel-call",
    ] {
        assert!(t.contains(want), "{want}: {t}");
    }
}

#[test_id(tt41lsm)]
#[test]
fn the_smokes_answers_render_a_fresh_config_carrying_its_tailscale_answer() {
    let root = TempDir::new("smoke-answers-init");
    let o = opts(&root);
    let h = Fake::new();
    let s = Smoke {
        h: &h,
        o: &o,
        pass: 0,
        fail: 0,
        lines: Vec::new(),
        deadline: None,
        blocked: None,
        item: None,
        kicks: RefCell::new(Vec::new()),
        prefix: "",
    };
    let answers = spira_config::init::parse_answers(&s.answers_text()).unwrap();
    let conf_d = spira_config::process::fixture_home().join("conf.d");
    let env: std::collections::BTreeMap<String, String> =
        [("HOME".to_string(), root.join("home").display().to_string())]
            .into_iter()
            .collect();
    let reg = spira_config::init::Registry {
        conf_d: &conf_d,
        env: &env,
    };
    let out = root.join("fresh/config");
    let tailscale = answers.get("tailscale").map_or("true", String::as_str);
    let text = spira_config::init::render(&answers, &out, &reg).unwrap();
    assert!(text.contains(&format!("tailscale = {tailscale}")), "{text}");
    let data = o.home.join(".local/share/spira/metrics");
    assert!(
        text.contains(&format!("metrics_data = \"{}\"", data.display())),
        "{text}"
    );
    assert!(
        text.contains("metrics_grafana_addr = \"127.0.0.1:3000\""),
        "{text}"
    );
}

#[test_id(tikhgy8)]
#[test]
fn a_fail_annotation_holds_the_whole_record_of_the_step() {
    let log = "  ok    spira-install\n  FAIL  install-tarball: `release install-tarball --answers a` exit 1\nrelease: no registered default for typed key(s) — answer them: tailscale\n100% done\n\n  FAIL  doctor: not ready\n  FAIL  world: not reached — install-tarball failed\n  ok    other\n2 passed, 3 failed\nverdict: FAIL\n";
    assert_eq!(
        annotate::annotations(log),
        vec![
            "::error::  FAIL  install-tarball: `release install-tarball --answers a` exit 1%0Arelease: no registered default for typed key(s) — answer them: tailscale%0A100%25 done",
            "::error::  FAIL  doctor: not ready",
            "::error::  FAIL  world: not reached — install-tarball failed",
        ]
    );
}

#[test_id(ts7nw4w)]
#[test]
fn a_record_ends_at_the_next_ok_line() {
    let log = "  FAIL  a: exit 1\nwhy a\n  ok    b\nnot a record line\n1 passed, 1 failed\n";
    assert_eq!(
        annotate::annotations(log),
        vec!["::error::  FAIL  a: exit 1%0Awhy a"]
    );
}

#[test_id(to1gjlx)]
#[test]
fn smoke_annotate_reads_the_log_and_refuses_a_missing_path_or_no_path() {
    let root = TempDir::new("smoke-annotate");
    let log = root.path().join("smoke.log");
    fs::write(&log, "  FAIL  a: exit 1\nwhy\n0 passed, 1 failed\n").unwrap();
    let arg = |p: &Path| vec![p.display().to_string()];
    assert_eq!(annotate::main(&arg(&log)), 0);
    assert_eq!(annotate::main(&arg(&root.path().join("absent.log"))), 2);
    assert_eq!(annotate::main(&[]), 2);
}

/// The FAIL record of the glibc check, and the verdict's code.
fn glibc_fail(f: &Fake, o: &Opts) -> (u8, String) {
    let v = run(f, o).unwrap();
    let t = text(&v);
    assert!(
        t.contains("  ok    landed"),
        "the loop is still proven: {t}"
    );
    let record = t
        .split("  FAIL  glibc: ")
        .nth(1)
        .unwrap_or_else(|| panic!("no glibc FAIL: {t}"))
        .split("\n  ok    ")
        .next()
        .unwrap()
        .to_string();
    (v.code(), record)
}

#[test_id(toojia0)]
#[test]
fn a_loader_warning_from_the_driver_under_the_oldest_glibc_is_fail_carrying_it() {
    let root = TempDir::new("smoke-glibc-loader");
    let f = Fake {
        floor_driver: (DRIVER.0, DRIVER.1, LOADER),
        ..Fake::new()
    };
    let (code, record) = glibc_fail(&f, &opts(&root));
    assert_eq!(code, 1);
    for want in ["spira-bin/round-vm driver", "exit 0", LOADER.trim_end()] {
        assert!(record.contains(want), "{want}: {record}");
    }
}

#[test_id(tq061or)]
#[test]
fn a_driver_contract_missing_or_different_under_the_oldest_glibc_is_fail_naming_both() {
    for (stdout, got) in [
        ("release=0.1.0\n", "no contract= line"),
        ("release=0.1.0\ncontract=fff999\n", "fff999"),
    ] {
        let root = TempDir::new("smoke-glibc-contract");
        let f = Fake {
            floor_driver: (0, stdout, ""),
            ..Fake::new()
        };
        let (code, record) = glibc_fail(&f, &opts(&root));
        assert_eq!(code, 1);
        assert!(
            record.contains(&format!("abc123 on this host, {got} under glibc 2.35")),
            "{record}"
        );
    }
}

#[test_id(tcyc2mt)]
#[test]
fn the_same_contract_under_a_different_release_line_passes() {
    let root = TempDir::new("smoke-glibc-release");
    let f = Fake {
        floor_driver: (0, "release=9.9.9\ncontract=abc123\n", ""),
        ..Fake::new()
    };
    let t = text(&run(&f, &opts(&root)).unwrap());
    assert!(t.contains("  ok    glibc"), "{t}");
}

#[test_id(tu1y2vu)]
#[test]
fn a_loader_warning_from_work_under_the_oldest_glibc_is_fail() {
    let root = TempDir::new("smoke-glibc-work");
    let f = Fake {
        floor_work: (0, "# work\n", LOADER),
        ..Fake::new()
    };
    let (code, record) = glibc_fail(&f, &opts(&root));
    assert_eq!(code, 1);
    assert!(
        record.contains("spira-bin/work prime") && record.contains(LOADER.trim_end()),
        "{record}"
    );
}

#[test_id(ty18ulg)]
#[test]
fn every_binary_needing_a_newer_glibc_is_named_in_one_fail() {
    let root = TempDir::new("smoke-glibc-needs");
    let o = opts(&root);
    let bin = o.current().join("bin");
    std::fs::write(bin.join("weakly"), verneed_image(&[("GLIBC_2.39", true)])).unwrap();
    std::fs::write(
        bin.join("strongly"),
        verneed_image(&[("GLIBC_2.35", false), ("GLIBC_2.38", false)]),
    )
    .unwrap();
    std::fs::write(
        bin.join("abi"),
        verneed_image(&[("GLIBC_ABI_DT_RELR", false)]),
    )
    .unwrap();
    std::fs::write(bin.join("script"), "#!/bin/sh\n").unwrap();
    let (code, record) = glibc_fail(&Fake::new(), &o);
    assert_eq!(code, 1);
    for want in [
        "bin/weakly needs GLIBC_2.39, above glibc 2.35",
        "bin/strongly needs GLIBC_2.38, above glibc 2.35",
        "bin/abi needs GLIBC_ABI_DT_RELR",
    ] {
        assert!(record.contains(want), "{want}: {record}");
    }
    assert!(
        !record.contains("bin/work") && !record.contains("bin/script"),
        "{record}"
    );
}

#[test_id(t2bthbz)]
#[test]
fn the_readme_and_the_release_build_state_the_oldest_glibc_the_check_holds_to() {
    let (major, minor) = glibc::MIN_GLIBC;
    let readme = include_str!("../../README.md");
    assert!(readme.contains(&format!("**glibc {major}.{minor}**")));
    let makefile = include_str!("../../../Makefile");
    assert!(makefile.contains(&format!("MIN_GLIBC := {major}.{minor}\n")));
}

#[test_id(tvhs66s)]
#[test]
fn an_image_that_is_not_the_oldest_glibc_or_cannot_be_pulled_is_fail_not_a_run() {
    for (fake, want) in [
        (
            Fake {
                image_glibc: "glibc 2.39\n",
                ..Fake::new()
            },
            ["the image is not glibc 2.35", "getconf", "glibc 2.39"],
        ),
        (
            Fake {
                pull_rc: 125,
                ..Fake::new()
            },
            ["pull --quiet", "exit 125", "no route to registry"],
        ),
    ] {
        let root = TempDir::new("smoke-glibc-image");
        let (code, record) = glibc_fail(&fake, &opts(&root));
        assert_eq!(code, 1);
        for w in want {
            assert!(record.contains(w), "{w}: {record}");
        }
        assert!(
            !fake
                .log
                .borrow()
                .iter()
                .any(|c| c.line().ends_with("work prime")),
            "nothing is run in an unproven image"
        );
    }
}

#[test_id(tk2p822)]
#[test]
fn a_run_that_exits_non_zero_or_says_nothing_is_fail() {
    for (fake, want) in [
        (
            Fake {
                floor_driver: (3, DRIVER.1, ""),
                ..Fake::new()
            },
            "spira-bin/round-vm driver` exit 3",
        ),
        (
            Fake {
                native_driver: (4, DRIVER.1, ""),
                ..Fake::new()
            },
            "bin/round-vm driver` exit 4",
        ),
        (
            Fake {
                floor_work: (5, "# work\n", ""),
                ..Fake::new()
            },
            "spira-bin/work prime` exit 5",
        ),
        (
            Fake {
                floor_work: (0, "", ""),
                ..Fake::new()
            },
            "spira-bin/work prime` exit 0",
        ),
    ] {
        let root = TempDir::new("smoke-glibc-exit");
        let (code, record) = glibc_fail(&fake, &opts(&root));
        assert_eq!(code, 1);
        assert!(record.contains(want), "{want}: {record}");
    }
}

#[test_id(t7y2hk2)]
#[test]
fn a_bin_directory_holding_no_elf_binary_is_fail() {
    let root = TempDir::new("smoke-glibc-empty");
    let o = opts(&root);
    for name in ["round-vm", "work"] {
        std::fs::write(o.current().join("bin").join(name), "#!/bin/sh\n").unwrap();
    }
    let (code, record) = glibc_fail(&Fake::new(), &o);
    assert_eq!(code, 1);
    assert!(record.contains("no ELF binary in"), "{record}");
}

#[test_id(tuwoqh2)]
#[test]
fn a_second_item_lands_through_the_registered_executor_and_both_items_pass() {
    let root = TempDir::new("smoke-executor-lands");
    let f = Fake::new();
    let v = run(&f, &with_executor(&root)).unwrap();
    assert_eq!(v.fail, 0, "{}", text(&v));
    for name in [
        "executor registered",
        "executor landed",
        "executor session recorded",
    ] {
        assert!(
            text(&v).contains(&format!("ok    {name}")),
            "{name}: {}",
            text(&v)
        );
    }
    let log = f.log.borrow();
    let register = log
        .iter()
        .find(|c| c.prog == "spira-config" && c.line().contains("executor.independent.command"))
        .expect("the executor is registered through spira-config");
    assert!(
        register.line().contains("built/linux-executor"),
        "{}",
        register.line()
    );
    assert!(register.line().contains("--state"), "{}", register.line());
    let host = root.join("tmp/executor-host");
    let path = format!("PATH={}:{}", host.display(), system_paths::SYSTEM_PATH);
    let command = format!("[\"{}/env\",\"{path}\"", system_paths::USR_BIN);
    assert!(register.line().contains(&command), "{}", register.line());
    let held: Vec<_> = std::fs::read_dir(&host)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(held, ["saga-adapter"]);
    assert!(log
        .iter()
        .any(|c| c.line().contains("persona.builder.executor independent")));
}

#[test_id(txmaivj)]
#[test]
fn an_executor_item_that_does_not_land_fails_the_smoke_naming_the_executor() {
    let root = TempDir::new("smoke-executor-fails");
    let mut f = Fake::new();
    f.executor_lands = false;
    let v = run(&f, &with_executor(&root)).unwrap();
    assert_eq!(v.code(), 1);
    assert!(
        text(&v)
            .lines()
            .any(|l| l.contains("FAIL") && l.contains("executor landed")),
        "{}",
        text(&v)
    );
    assert!(
        text(&v).contains("ok    landed"),
        "the item on local still landed: {}",
        text(&v)
    );
}

#[test_id(t9rbg0v)]
#[test]
fn without_an_executor_the_smoke_files_one_item_and_registers_nothing() {
    let root = TempDir::new("smoke-no-executor");
    let f = Fake::new();
    let v = run(&f, &opts(&root)).unwrap();
    assert_eq!(v.fail, 0, "{}", text(&v));
    assert!(!f.log.borrow().iter().any(|c| c.prog == "spira-config"));
    assert!(!text(&v).contains("executor"));
}

#[test_id(tqcgkeb)]
#[test]
fn an_executor_that_refused_the_session_records_no_run_even_when_the_item_landed() {
    let root = TempDir::new("smoke-executor-no-run");
    let mut f = Fake::new();
    f.executor_ran = false;
    let v = run(&f, &with_executor(&root)).unwrap();
    assert_eq!(v.code(), 1);
    assert!(
        text(&v)
            .lines()
            .any(|l| l.contains("FAIL") && l.contains("executor session recorded")),
        "{}",
        text(&v)
    );
}

#[test_id(tp7r2mc)]
#[test]
fn the_drills_probe_asks_for_the_pinned_environment_only_where_the_host_holds_one() {
    let t = TempDir::new("smoke-probe");
    let (repo, home) = (t.join("repo"), t.join("home"));
    let lib = || std::fs::read_to_string(repo.join("drill-probe/src/lib.rs")).unwrap();
    super::write_probe(&repo, &home).unwrap();
    assert!(!lib().contains("split_paths"), "{}", lib());
    let pinned = home.join(".local/lib/spira-env/bin");
    std::fs::create_dir_all(&pinned).unwrap();
    super::write_probe(&repo, &home).unwrap();
    assert!(
        lib().contains(&format!("Path::new({pinned:?})")),
        "{}",
        lib()
    );
}
