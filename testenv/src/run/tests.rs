//! The whole pipeline against a real temporary git repository, a fake container runtime and a
//! fake builder: the contract of DESIGN.md §2 and §4, end to end, without podman or cargo.

use super::*;

// ---- the skip contract (DESIGN.md §3.7): fail closed, not open --------------------------

#[test_id(tmhv2vv)]
#[test]
fn the_verdict_line_records_slot_wait_and_suite_time_separately() {
    let timed = Finish {
        timing: Some(Box::new((1212, 62))),
        ..Finish::green(1)
    };
    assert_eq!(
        timed.verdict_line(),
        "VERDICT GREEN ran=1 slot_wait=1212s suite=62s"
    );
    let fault = Finish {
        timing: Some(Box::new((7, 600))),
        ..Finish::fault(2, "over-cap", 0)
    };
    assert_eq!(
        fault.verdict_line(),
        "VERDICT FAULT rc=2 ran=0 reason=over-cap slot_wait=7s suite=600s"
    );
}

#[test_id(trof4xj)]
#[test]
fn verdict_lines() {
    assert_eq!(Finish::green(3).verdict_line(), "VERDICT GREEN ran=3");
    assert_eq!(
        Finish::nothing().verdict_line(),
        "VERDICT GREEN ran=0 selected=0"
    );
    assert_eq!(
        Finish {
            rc: 1,
            ran: 5,
            red: 2,
            reason: None,
            cached: None,
            selected_none: false,
            deferred: None,
            skipped: 0,
            session: None,
            timing: None,
            named: None,
        }
        .verdict_line(),
        "VERDICT RED ran=5 red=2"
    );
    assert_eq!(
        Finish {
            rc: 1,
            ran: 5,
            red: 1,
            reason: None,
            cached: None,
            selected_none: false,
            deferred: None,
            skipped: 0,
            session: None,
            named: Named::boxed(
                Some("test-x.sh: case 3 b at spira/test-x.sh:9".into()),
                None
            ),
            timing: None,
        }
        .verdict_line(),
        "VERDICT RED ran=5 red=1 first=test-x.sh: case 3 b at spira/test-x.sh:9"
    );
    assert_eq!(
        Finish {
            deferred: Some((5, 300)),
            ..Finish::green(7)
        }
        .verdict_line(),
        "VERDICT GREEN ran=7 deferred=5 (deadline 300s)"
    );
    assert_eq!(
        Finish {
            rc: 1,
            ran: 2,
            red: 1,
            reason: None,
            cached: None,
            selected_none: false,
            deferred: Some((3, 60)),
            skipped: 0,
            session: None,
            timing: None,
            named: None,
        }
        .verdict_line(),
        "VERDICT RED ran=2 red=1 deferred=3 (deadline 60s)"
    );
    assert_eq!(
        Finish {
            skipped: 4,
            ..Finish::green(9)
        }
        .verdict_line(),
        "VERDICT GREEN ran=9 skipped=4"
    );
    assert_eq!(
        Finish {
            rc: 1,
            ran: 5,
            red: 2,
            reason: None,
            cached: None,
            selected_none: false,
            deferred: None,
            skipped: 3,
            session: None,
            timing: None,
            named: None,
        }
        .verdict_line(),
        "VERDICT RED ran=5 red=2 skipped=3"
    );
    assert_eq!(
        Finish::fault(3, "install", 0).verdict_line(),
        "VERDICT FAULT rc=3 ran=0 reason=install"
    );
    assert_eq!(
        Finish::green(1).verdict_line_filtered(Some("a,b")),
        "VERDICT GREEN ran=1 tests=a,b"
    );
    assert_eq!(
        Finish {
            named: Named::boxed(Some("unit-tests.sh: case 1 x".into()), None),
            ..Finish {
                rc: 1,
                red: 1,
                ..Finish::green(1)
            }
        }
        .verdict_line_filtered(Some("x")),
        "VERDICT RED ran=1 red=1 tests=x first=unit-tests.sh: case 1 x"
    );
}

#[test_id(t8qz7gu)]
#[test]
fn a_run_whose_preflight_finds_a_missing_host_dependency_is_a_harness_fault_not_a_red() {
    let suites = testkit::TempDir::new("testenv-preflight-suites");
    fs::write(
        suites.join("test-a.sh"),
        "#!/usr/bin/env bash\n# host-requires: spira-no-such-tool\necho ok\n",
    )
    .unwrap();
    let dir = suites.path().display().to_string();
    let (last, _, _, lines) = admission_wait::run_flags_env(
        "none",
        "test-a.sh",
        None,
        None,
        &["--suites", "test-a.sh"],
        "",
        &[("SPIRA_BATCH_SUITE_DIR", &dir)],
    );
    assert!(
        last.starts_with("VERDICT FAULT rc=2 ran=0 reason=preflight"),
        "{lines:#?}"
    );
}

// ---- --artifacts: prebuilt executables, no cargo (DESIGN.md D8) ------------------------

// ---- the whole trial under the budget (DESIGN.md §11, D9) -------------------------------

// ---- a caught signal mid-build ends the run, not just the wait (sp-tcarr) ---------------

// ---- warm slots (DESIGN.md §11.2, D10) -------------------------------------------------

// ---------------------------------------------------------------- admission (sp-f4ig1)

#[test_id(t85ceeg)]
#[test]
fn a_run_with_no_warm_slot_and_no_deadline_never_sweeps_inline() {
    assert_eq!(sweep_placement(None), SweepPlacement::Detached);
    assert_eq!(sweep_placement(Some(0)), SweepPlacement::WarmRefill);
}

// ---- a caught signal while waiting for an admission slot ends the wait (sp-1qbffh) ----------

mod admission_wait {
    use super::*;
    use crate::cli::{parse, Invocation};
    use crate::fixture::fake::FakeRuntime;
    use std::collections::HashMap;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    struct NoBuild;
    impl Builder for NoBuild {
        fn build(&self, _: &Path, _: &str, _: Option<Instant>) -> Result<Duration, BuildError> {
            Ok(Duration::from_millis(1))
        }
    }

    fn test_settings(env: &HashMap<String, String>) -> Settings {
        let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
        fn parsed<T: std::str::FromStr>(v: Option<String>) -> Option<T> {
            v.and_then(|v| v.trim().parse().ok())
        }
        macro_rules! num {
            ($k:expr) => {
                parsed(get($k))
            };
        }
        let run = get("SPIRA_RUN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("{}-run", system_paths::NONEXISTENT)));
        Settings {
            resume: get("SPIRA_TESTENV_RESUME"),
            tier_events: get(gate::tier::EVENTS_ENV).map(PathBuf::from),
            results_root: get("SPIRA_BATCH_RESULTS")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("batch-results")),
            verdicts: get("SPIRA_VERDICTS")
                .map(PathBuf::from)
                .unwrap_or_else(|| run.join("verdicts")),
            verdict_ttl: num!("SPIRA_VERDICT_TTL").unwrap_or(86_400),
            repeat_reason: get("SPIRA_VERDICT_REPEAT_CONSIDERED"),
            suite_timeout: num!("SPIRA_SUITE_TIMEOUT").unwrap_or(600),
            suite_cap: num!("SPIRA_TESTENV_SUITE_CAP").unwrap_or(900),
            gate_cap: num!("SPIRA_TESTENV_GATE_CAP").unwrap_or(300),
            build_hang_secs: num!("SPIRA_TESTENV_BUILD_HANG_SECS").unwrap_or(1800),
            unit_deadline: (num!("SPIRA_UNIT_TEST_DEADLINE_SECS").unwrap_or(60), 2),
            integration_deadline: (
                num!("SPIRA_INTEGRATION_TEST_DEADLINE_SECS").unwrap_or(60),
                2,
            ),
            slot_wait: num!("SPIRA_TESTENV_SLOT_WAIT").unwrap_or(600),
            run_scope: false,
            mem_per_suite_mib: num!("SPIRA_BATCH_MEM_PER_SUITE_MIB").unwrap_or(192),
            orphan_min_age: num!("SPIRA_BATCH_ORPHAN_MIN_AGE").unwrap_or(3600),
            orphan_prefix: get("SPIRA_BATCH_ORPHAN_PREFIX")
                .unwrap_or_else(|| "spira-batch-".into()),
            exec_fault_threshold: num!("SPIRA_BATCH_EXEC_FAULT_THRESHOLD").unwrap_or(5).max(1),
            liveness_retries: num!("SPIRA_BATCH_LIVENESS_RETRIES").unwrap_or(3).max(1),
            liveness_sleep: num!("SPIRA_BATCH_LIVENESS_SLEEP").unwrap_or(3),
            instance: get("SPIRA_BATCH_INSTANCE"),
            suite_dir: get("SPIRA_BATCH_SUITE_DIR").map(PathBuf::from),
            skip_install: env
                .get("SPIRA_BATCH_SKIP_INSTALL")
                .is_some_and(|v| !v.is_empty()),
            mail_cmd: get("SPIRA_BATCH_MAIL_CMD").map(PathBuf::from),
            incident_cmd: get("SPIRA_BATCH_INCIDENT_CMD").map(PathBuf::from),
            skuld_label: get("SPIRA_SKULD_LABEL").unwrap_or_else(|| "skuld".into()),
            round_batch_id: get("SPIRA_ROUND_BATCH_ID"),
            round_members: num!("SPIRA_ROUND_MEMBERS").unwrap_or(0),
            pass_home: get("ROUND_PASS_HOME").map(PathBuf::from),
            run_id: get("GITHUB_RUN_ID")
                .or_else(|| get("SPIRA_BATCH_RUN_ID"))
                .unwrap_or_else(|| "local-1000".into()),
            scratch_slots: num!("SPIRA_TESTENV_SCRATCH_SLOTS").unwrap_or(4),
            max_runs: num!("SPIRA_TESTENV_MAX_RUNS").unwrap_or(5),
            scratch_root: run.join("scratch"),
            unit_runner: get("SPIRA_TESTENV_UNIT_RUNNER")
                .map(|v| crate::sandbox::Runner::parse(&v).unwrap())
                .unwrap_or(crate::sandbox::Runner::Container),
            testenv_network: get("SPIRA_TESTENV_NETWORK")
                .map(|v| spira_config::testenv_network::Network::parse(&v).unwrap())
                .unwrap_or(spira_config::testenv_network::Network::Default),
            testenv_security: get("SPIRA_TESTENV_FIXTURE_SECURITY")
                .map(|v| {
                    let words: Vec<String> = v.split_whitespace().map(String::from).collect();
                    spira_config::testenv_security::FixtureSecurity::parse(&words).unwrap()
                })
                .unwrap_or(spira_config::testenv_security::FixtureSecurity::Builtin),
            sandbox_target_root: get("SPIRA_TESTENV_SANDBOX_TARGET_ROOT").unwrap_or_default(),
            sandbox_target_keep: num!("SPIRA_TESTENV_SANDBOX_TARGET_KEEP").unwrap_or(24),
            results_retention: spira_config::results_retention::Retention {
                keep_days: 7,
                max: 50,
                rounds_keep: num!("SPIRA_ROUNDS_KEEP").unwrap_or(100),
            },
            pids_limit: 32768,
            sccache_addr: get("SPIRA_SCCACHE_DAV_ADDR").unwrap_or_default(),
            foreign_target_idle_hours: 48,
            warm_slots: num!("SPIRA_TESTENV_WARM_SLOTS").unwrap_or(3),
            setup_share: num!("SPIRA_TESTENV_SETUP_SHARE")
                .unwrap_or(50u64)
                .clamp(10, 90),
            warm_boot_timeout: num!("SPIRA_TESTENV_WARM_BOOT_TIMEOUT")
                .unwrap_or(600u64)
                .max(1),
            landing_containers: get("SPIRA_LANDING_CONTAINERS").map(PathBuf::from),
            spira_db: get("SPIRA_DB"),
            otlp_endpoint: get("SPIRA_OTEL_COLLECTOR_ENDPOINT").unwrap_or_default(),
            run,
        }
    }

    pub(super) fn git(dir: &Path, cmd: &str) {
        let ok = Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .env("GIT_AUTHOR_DATE", "2020-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2020-01-01T00:00:00Z")
            .status()
            .unwrap()
            .success();
        assert!(ok, "{cmd}");
    }

    /// Runs `testenv --suites <suite> topic` with `pool` full of a live holder, a `sleep` that
    /// cancels this thread on its first call and panics on its fifth. Returns the last line
    /// and the files left in the pool directory.
    fn run_cancelled_while_waiting(pool: &str, suite: &str) -> (String, Vec<String>, usize) {
        let (last, left, slept, _) = run_with_deny(pool, suite, None, None);
        (last, left, slept)
    }

    /// As above over the suites of the csv `suite`, with `deny` as the run's deny-list file; also the output lines.
    fn run_with_deny(
        pool: &str,
        suite: &str,
        deny: Option<&str>,
        state: Option<&str>,
    ) -> (String, Vec<String>, usize, Vec<String>) {
        run_flags(pool, suite, deny, state, &["--suites", suite], "")
    }

    /// As above with the run's own flags; `shell_only` makes the branch touch a script, not crate `c`.
    pub(super) fn run_flags(
        pool: &str,
        suite: &str,
        deny: Option<&str>,
        state: Option<&str>,
        flags: &[&str],
        shell_only: &str,
    ) -> (String, Vec<String>, usize, Vec<String>) {
        run_flags_env(pool, suite, deny, state, flags, shell_only, &[])
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_flags_env(
        pool: &str,
        suite: &str,
        deny: Option<&str>,
        state: Option<&str>,
        flags: &[&str],
        shell_only: &str,
        more_env: &[(&str, &str)],
    ) -> (String, Vec<String>, usize, Vec<String>) {
        run_flags_rt(
            pool,
            suite,
            deny,
            state,
            flags,
            shell_only,
            more_env,
            &|_, _| {},
            &|| {},
        )
    }

    /// As above; `setup` adds the fake container's answers, given the run's scratch root, and
    /// `after` looks at that root once the run is over, before it is removed.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_flags_rt(
        pool: &str,
        suite: &str,
        deny: Option<&str>,
        state: Option<&str>,
        flags: &[&str],
        shell_only: &str,
        more_env: &[(&str, &str)],
        setup: &dyn Fn(&FakeRuntime, &Path),
        after: &dyn Fn(),
    ) -> (String, Vec<String>, usize, Vec<String>) {
        run_flags_built(
            pool, suite, deny, state, flags, shell_only, more_env, setup, after, &NoBuild,
        )
    }

    /// As above with the run's own host builder.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_flags_built(
        pool: &str,
        suite: &str,
        deny: Option<&str>,
        state: Option<&str>,
        flags: &[&str],
        shell_only: &str,
        more_env: &[(&str, &str)],
        setup: &dyn Fn(&FakeRuntime, &Path),
        after: &dyn Fn(),
        builder: &dyn Builder,
    ) -> (String, Vec<String>, usize, Vec<String>) {
        let root = testkit::TempDir::new("testenv-admission-cancel");
        let (repo, harness, owner) = (root.join("repo"), root.join("harness"), root.join("owner"));
        for d in [&repo.join("spira"), &harness.join("spira"), &owner] {
            fs::create_dir_all(d).unwrap();
        }
        for one in suite.split(',') {
            fs::write(
                repo.join("spira").join(one),
                "#!/usr/bin/env bash\nset -uo pipefail\necho ok\n",
            )
            .unwrap();
        }
        if let Some(text) = state {
            fs::write(repo.join("spira/suite-state"), text).unwrap();
        }
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(repo.join("c/src")).unwrap();
        fs::write(
            repo.join("Cargo.toml"),
            "[workspace]\nmembers = [\"c\"]\nresolver = \"2\"\n",
        )
        .unwrap();
        fs::write(
            repo.join("c/Cargo.toml"),
            "[package]\nname = \"c\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(repo.join("c/src/lib.rs"), "").unwrap();
        git(&repo, "git init -q -b main && git add . && git commit -qm base && git checkout -qb topic && echo '// x' > c/src/lib.rs && git add . && git commit -qm topic && git checkout -q main");
        if !shell_only.is_empty() {
            fs::write(
                repo.join("c/src/lib.rs"),
                format!("#[test]\nfn {shell_only}() {{}}\n"),
            )
            .unwrap();
            fs::create_dir_all(repo.join("d/src")).unwrap();
            fs::write(
                repo.join("Cargo.toml"),
                "[workspace]\nmembers = [\"c\", \"d\"]\nresolver = \"2\"\n",
            )
            .unwrap();
            fs::write(
                repo.join("d/Cargo.toml"),
                "[package]\nname = \"d\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            )
            .unwrap();
            fs::write(repo.join("d/src/lib.rs"), "").unwrap();
            git(&repo, "git add . && git commit -qm held && git checkout -qb shell && git commit -q --allow-empty -m s && echo '#!/bin/sh' > spira/x.sh && git add . && git commit -qm sh && git checkout -q main");
        }
        let deny_file = root.join("deny-list");
        let mut extra = vec![];
        if let Some(text) = deny {
            fs::write(&deny_file, text).unwrap();
            extra.push(("SPIRA_TEST_DENY_LIST", deny_file.display().to_string()));
        }
        let env: HashMap<String, String> = [
            ("SPIRA_RUN", root.join("run").display().to_string()),
            ("SPIRA_BATCH_LIVENESS_SLEEP", "0".into()),
            ("TESTENV_SUITES_AT_ONCE", "2".into()),
            ("CARGO_BUILD_JOBS", "4".into()),
            ("SPIRA_TEST_PAR", "4".into()),
            ("SPIRA_TESTENV_WARM_SLOTS", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0".into()),
            ("SPIRA_TESTENV_MAX_RUNS", "99".into()),
            ("SPIRA_UNIT_PAR", "1".into()),
            ("SPIRA_TEST_PAR", "1".into()),
            ("HOME", root.display().to_string()),
        ]
        .into_iter()
        .chain(extra)
        .map(|(k, v)| (k.to_string(), v))
        .chain(more_env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
        let start =
            spira_config::admission::Procs::start_of(&spira_config::admission::RealProcs, 1)
                .expect("pid 1");
        let dir = root.join(format!("run/{pool}-admission"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("slot.1"),
            format!(
                "pid=1 start={start} who=blocker since={} waited=0 last=0\n",
                spira_config::admission::now_epoch()
            ),
        )
        .unwrap();

        let cut = Arc::new(AtomicBool::new(false));
        crate::runtime::LOCAL_CANCEL.with(|l| *l.borrow_mut() = Some(cut.clone()));
        let (sleeps, tripped) = (AtomicUsize::new(0), cut.clone());
        let sleep = |_: Duration| {
            let n = sleeps.fetch_add(1, Ordering::SeqCst) + 1;
            assert!(n < 5, "still waiting after cancel");
            tripped.store(true, Ordering::SeqCst);
        };
        let lines = std::sync::Mutex::new(vec![]);
        let envf = |k: &str| env.get(k).cloned();
        let out = |l: &str| lines.lock().unwrap().push(l.to_string());
        let rt = FakeRuntime::new();
        setup(&rt, &root);
        let exe = root.join("runner-exe");
        fs::write(&exe, b"runner").unwrap();
        let deps = Deps {
            rt: &rt,
            tier_host: &crate::fixture::fake::NO_HOST,
            builder,
            harness: Harness {
                root: harness.clone(),
            },
            env: &envf,
            config: None,
            repo_root: &|_| None,
            policy: &|_| Ok(None),
            settings: test_settings(&env),
            stdin: &String::new,
            out: &out,
            owner_dir: owner.clone(),
            cwd: root.to_path_buf(),
            runner_identity: b"runner-v1".to_vec(),
            warm_refill: &|_, _, _| {},
            spawn_sweep: &|_| {},
            runner_exe: exe,
            sleep: &sleep,
        };
        let branch = if shell_only.is_empty() {
            "topic"
        } else {
            "shell"
        };
        let full: Vec<String> = flags
            .iter()
            .chain([&branch])
            .map(|s| s.to_string())
            .chain([repo.display().to_string()])
            .collect();
        let inv = parse(&full).unwrap();
        assert!(matches!(inv, Invocation::Run(_)));
        execute(inv, &deps);
        after();
        crate::runtime::LOCAL_CANCEL.with(|l| *l.borrow_mut() = None);
        let last = lines.lock().unwrap().last().cloned().unwrap_or_default();
        let left = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("slot.") || n.starts_with("wait."))
            .collect();
        let all = lines.lock().unwrap().clone();
        (last, left, sleeps.load(Ordering::SeqCst), all)
    }

    #[test_id(tlctjz5)]
    #[test]
    fn an_offline_run_never_takes_a_spare_booted_with_a_network() {
        let _env = testkit::env_read();
        for (network, taken) in [("default", true), ("offline", false)] {
            let setup = |rt: &FakeRuntime, root: &Path| {
                let scratch = root.join("run/scratch");
                fs::create_dir_all(&scratch).unwrap();
                let spare = crate::warm::Spare {
                    name: "spira-warm-0-1-2".into(),
                    tag: "tag123".into(),
                    booted: 1,
                };
                crate::warm::write_spare(&crate::warm::paths(&scratch, 0).2, &spare).unwrap();
                rt.running_answers(&[Some("true")]);
            };
            let (_, _, _, lines) = run_flags_rt(
                "none",
                "a.sh",
                None,
                None,
                &["--suites", "a.sh", "--deadline", "600"],
                "",
                &[
                    ("SPIRA_TESTENV_WARM_SLOTS", "1"),
                    ("SPIRA_TESTENV_NETWORK", network),
                ],
                &setup,
                &|| {},
            );
            let seen = lines.join("\n");
            let refused = seen.contains("the image is now tag123+offline");
            assert_eq!(refused, !taken, "{network}: {seen}");
            assert!(seen.contains("warm slot 0"), "{network}: {seen}");
        }
    }

    pub(super) fn find_file(dir: &Path, rel: &str) -> Option<PathBuf> {
        let here = dir.join(rel);
        if here.is_file() {
            return Some(here);
        }
        fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .find_map(|e| find_file(&e.path(), rel))
    }

    #[test_id(tughh6n)]
    #[test]
    fn a_run_naming_no_suites_over_an_undeclared_tree_runs_nothing_and_says_so() {
        let (last, _, _, lines) = run_flags("none", "test-a.sh", None, None, &[], "");
        assert!(
            last.starts_with("VERDICT GREEN ran=0 selected=0"),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.contains(
                "no --suites and the tree declares no .spira/testenv.toml — nothing to run"
            )),
            "{lines:#?}"
        );
    }

    #[test_id(t36eoy3)]
    #[test]
    fn a_container_unit_run_leaves_the_script_a_writable_copy_and_removes_it_once_read() {
        use std::os::unix::fs::PermissionsExt;
        let seen = Arc::new(std::sync::Mutex::new(None::<(PathBuf, u32, u64)>));
        let at_exec = seen.clone();
        let setup = move |rt: &FakeRuntime, root: &Path| {
            let (root, at_exec) = (root.to_path_buf(), at_exec.clone());
            rt.on(
                |r| {
                    r.argv
                        .get(1)
                        .is_some_and(|a| a.ends_with("spira/unit-tests.sh"))
                },
                move |_| {
                    if let Some(copy) = find_file(&root, crate::unit::CLEAN_REPORT_REL) {
                        let meta = fs::metadata(&copy).unwrap();
                        *at_exec.lock().unwrap() =
                            Some((copy.clone(), meta.permissions().mode() & 0o777, meta.len()));
                        fs::write(
                            &copy,
                            r#"{"at":"2026-09-29T19:18:40.000000000Z","rc":0,"acts":[]}"#,
                        )
                        .unwrap();
                    }
                    Default::default()
                },
            );
        };
        // Whether the copy and the directory holding it are there once the run is over.
        let left = std::cell::Cell::new(None);
        let after = || {
            left.set(
                seen.lock()
                    .unwrap()
                    .as_ref()
                    .map(|(copy, ..)| (copy.exists(), copy.parent().is_some_and(Path::is_dir))),
            );
        };
        let (_, _, _, lines) = run_flags_rt(
            "none",
            "unit-tests.sh",
            None,
            None,
            &["--suites", "unit-tests.sh"],
            "",
            &[],
            &setup,
            &after,
        );
        let (_, mode, len) = seen
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| panic!("the script ran and found the copy: {lines:?}"));
        assert_eq!(
            (mode, len),
            (0o666, 0),
            "empty, and the container's uid can rewrite it"
        );
        assert_eq!(
            left.get(),
            Some((false, true)),
            "the copy is removed once read, from a tree still there: {lines:?}"
        );
    }

    #[test_id(tyam2dp)]
    #[test]
    fn the_unit_script_is_handed_the_jobs_testenv_was_handed() {
        let jobs_given = |keys: &[(&str, &str)]| {
            let seen = Arc::new(std::sync::Mutex::new(None::<String>));
            let at_exec = seen.clone();
            let setup = move |rt: &FakeRuntime, _: &Path| {
                let at_exec = at_exec.clone();
                rt.on(
                    |r| {
                        r.argv
                            .get(1)
                            .is_some_and(|a| a.ends_with("spira/unit-tests.sh"))
                    },
                    move |req| {
                        *at_exec.lock().unwrap() =
                            req.env_value("CARGO_BUILD_JOBS").map(str::to_string);
                        Default::default()
                    },
                );
            };
            let flags = ["--suites", "unit-tests.sh"];
            run_flags_rt(
                "none",
                "unit-tests.sh",
                None,
                None,
                &flags,
                "",
                keys,
                &setup,
                &|| {},
            );
            let jobs = seen.lock().unwrap().clone();
            jobs
        };
        assert_eq!(
            jobs_given(&[("CARGO_BUILD_JOBS", "7")]).as_deref(),
            Some("7")
        );
        let gate = [("CARGO_BUILD_JOBS", ""), ("GATE_STEP_JOBS", "3")];
        assert_eq!(jobs_given(&gate).as_deref(), Some("3"));
        // The release in force's round script states none.
        let none = jobs_given(&[("CARGO_BUILD_JOBS", "")]);
        let stood_in = spira_config::admission::RUN_CARGO_JOBS.to_string();
        assert_eq!(none, Some(stood_in));
    }

    #[test_id(txxzj9f)]
    #[test]
    fn a_batch_container_started_in_a_builder_session_is_recorded_for_it_and_forgotten_once_gone() {
        use spira_config::session_containers::{owned, Who};
        let seen = Arc::new(std::sync::Mutex::new(None::<Vec<String>>));
        let root_seen = std::sync::Mutex::new(PathBuf::new());
        let setup = |rt: &FakeRuntime, root: &Path| {
            *root_seen.lock().unwrap() = root.to_path_buf();
            let (seen, run) = (seen.clone(), root.join("run"));
            *rt.on_testenv.lock().unwrap() = Some(Box::new(move |args| {
                if args.first().map(String::as_str) == Some("up") {
                    *seen.lock().unwrap() = Some(owned(&run, Who::Bead("sp-bt")));
                }
            }));
            rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n");
        };
        let after = || {};
        let more = [("SPIRA_WORK_BEAD_ID", "sp-bt")];
        let (_, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &more,
            &setup,
            &after,
        );
        let started = seen
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| panic!("the container came up: {lines:?}"));
        assert_eq!(started.len(), 1, "{started:?}");
        assert!(started[0].starts_with("spira-batch-"), "{started:?}");
        assert!(
            owned(&root_seen.lock().unwrap().join("run"), Who::Bead("sp-bt")).is_empty(),
            "{lines:?}"
        );
    }

    /// What the pass under `pass` has on record: each container's name and ID.
    fn on_record(pass: &Path) -> Vec<(String, Option<String>)> {
        use spira_config::pass_fixtures as records;
        records::all(pass)
            .unwrap()
            .iter()
            .map(|r| (records::container(r), records::id(r).unwrap()))
            .collect()
    }

    type Seen = Arc<std::sync::Mutex<Vec<Vec<(String, Option<String>)>>>>;

    /// One green suite, `ROUND_PASS_HOME` set to `pass` when given; what was on record under
    /// `watched` at `up` and while the suite ran.
    fn passed_run(watched: &Path, inside: bool, silent: bool) -> (Seen, Vec<String>) {
        let seen: Seen = Default::default();
        // Held until the run is over: a detached removal stays in flight under it.
        let (_in_flight, hold) = std::sync::mpsc::channel::<()>();
        let hold = std::cell::Cell::new(Some(hold));
        let setup = |rt: &FakeRuntime, _: &Path| {
            *rt.detached_hold.lock().unwrap() = hold.take();
            let (at_up, pass) = (seen.clone(), watched.to_path_buf());
            *rt.on_testenv.lock().unwrap() = Some(Box::new(move |args| {
                if args.first().map(String::as_str) == Some("up") {
                    // The client writes the ID, so a pass killed while `up` runs has it.
                    use spira_config::pass_fixtures as records;
                    let cids: Vec<String> = records::all(&pass)
                        .unwrap()
                        .iter()
                        .map(|r| records::cid_file(r).display().to_string())
                        .collect();
                    let asked = args.windows(2).find(|w| w[0] == "--id-file");
                    assert_eq!(asked.map(|w| &w[1]), cids.first(), "{args:?}");
                    at_up.lock().unwrap().push(on_record(&pass));
                }
            }));
            let (in_suite, pass) = (seen.clone(), watched.to_path_buf());
            rt.on_suite("test-a.sh", move |_| {
                in_suite.lock().unwrap().push(on_record(&pass));
                crate::runtime::ExecOutcome {
                    rc: 0,
                    output: "TAP version 14\n1..1\nok 1 - one\n".into(),
                }
            });
            *rt.daemon_silent.lock().unwrap() = silent;
        };
        let home = watched.display().to_string();
        let more: Vec<(&str, &str)> = if inside {
            vec![("ROUND_PASS_HOME", home.as_str())]
        } else {
            vec![]
        };
        let (last, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &more,
            &setup,
            &|| {},
        );
        assert!(last.starts_with("VERDICT GREEN ran=1"), "{lines:#?}");
        (seen, lines)
    }

    #[test_id(t59d96w)]
    #[test]
    fn a_pass_records_its_fixture_before_it_is_up_and_drops_the_record_once_it_is_gone() {
        let pass = testkit::TempDir::new("testenv-pass-home");
        let (seen, lines) = passed_run(pass.path(), true, false);
        let seen = seen.lock().unwrap().clone();
        let [at_up, in_suite] = &seen[..] else {
            panic!("{seen:?} {lines:#?}");
        };
        assert_eq!(at_up.len(), 1, "{at_up:?}");
        assert!(at_up[0].0.starts_with("spira-batch-"), "{at_up:?}");
        assert_eq!(
            in_suite[0].1,
            Some(format!("id-{}", in_suite[0].0)),
            "{in_suite:?}"
        );
        assert_eq!(on_record(pass.path()), [], "{lines:#?}");
    }

    #[test_id(tys25ky)]
    #[test]
    fn a_run_outside_a_pass_records_nothing() {
        let pass = testkit::TempDir::new("testenv-no-pass");
        let (seen, lines) = passed_run(pass.path(), false, false);
        assert_eq!(*seen.lock().unwrap(), [vec![], vec![]], "{lines:#?}");
        assert!(!pass.path().join("round-containers").exists());
    }

    #[test_id(tt412ih)]
    #[test]
    fn a_pass_keeps_the_record_while_the_daemon_does_not_confirm_the_container_gone() {
        let pass = testkit::TempDir::new("testenv-pass-unconfirmed");
        let (_, lines) = passed_run(pass.path(), true, true);
        let left = on_record(pass.path());
        assert_eq!(left.len(), 1, "{lines:#?}");
        assert_eq!(left[0].1, Some(format!("id-{}", left[0].0)));
    }

    #[test_id(t4p8ngv)]
    #[test]
    fn a_pass_keeps_the_record_of_a_failed_start_the_daemon_cannot_answer_for() {
        let pass = testkit::TempDir::new("testenv-pass-failed-up");
        let home = pass.path().display().to_string();
        let setup = |rt: &FakeRuntime, _: &Path| {
            rt.testenv_rc.lock().unwrap().insert("up".into(), 1);
            *rt.daemon_silent.lock().unwrap() = true;
        };
        let (_, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &[("ROUND_PASS_HOME", home.as_str())],
            &setup,
            &|| {},
        );
        let left = on_record(pass.path());
        assert_eq!(left.len(), 1, "{lines:#?}");
        assert_eq!(left[0].1, None, "{lines:#?}");
    }

    #[test_id(tcdp7o5)]
    #[test]
    fn no_suite_runs_on_a_fixture_the_pass_could_not_record() {
        let pass = testkit::TempDir::new("testenv-pass-unrecordable");
        let file = pass.path().join("a-file");
        fs::write(&file, "").unwrap();
        for (home, no_ids) in [(file.as_path(), false), (pass.path(), true)] {
            let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let setup = |rt: &FakeRuntime, _: &Path| {
                *rt.no_ids.lock().unwrap() = no_ids;
                let ran = ran.clone();
                rt.on_suite("test-a.sh", move |_| {
                    ran.store(true, Ordering::SeqCst);
                    Default::default()
                });
            };
            let home = home.display().to_string();
            let (last, _, _, lines) = run_flags_rt(
                "none",
                "test-a.sh",
                None,
                None,
                &["--suites", "test-a.sh"],
                "",
                &[("ROUND_PASS_HOME", home.as_str())],
                &setup,
                &|| {},
            );
            assert!(!ran.load(Ordering::SeqCst), "{lines:#?}");
            assert!(!last.starts_with("VERDICT GREEN"), "{lines:#?}");
        }
    }

    #[test_id(t8sz1kl)]
    #[test]
    fn a_pass_records_the_warm_spare_it_claims_and_drops_the_record_once_it_is_gone() {
        const SPARE: &str = "spira-warm-0-1-2";
        let _env = testkit::env_read();
        let pass = testkit::TempDir::new("testenv-pass-spare");
        let home = pass.path().display().to_string();
        let seen: Seen = Default::default();
        let setup = |rt: &FakeRuntime, root: &Path| {
            let scratch = root.join("run/scratch");
            fs::create_dir_all(&scratch).unwrap();
            let spare = crate::warm::Spare {
                name: SPARE.into(),
                tag: "tag123".into(),
                booted: 1,
            };
            crate::warm::write_spare(&crate::warm::paths(&scratch, 0).2, &spare).unwrap();
            rt.containers.lock().unwrap().push(SPARE.into());
            rt.running_answers(&[Some("true")]);
            // The claim's mount proof: the spare reads back the nonce written into the slot.
            let root = root.to_path_buf();
            rt.on(
                |r| r.argv[0] == "cat" && r.argv[1].ends_with(crate::warm::NONCE_FILE),
                move |_| crate::runtime::ExecOutcome {
                    rc: 0,
                    output: find_file(&root.join("run/scratch"), crate::warm::NONCE_FILE)
                        .map(|p| fs::read_to_string(p).unwrap())
                        .unwrap_or_default(),
                },
            );
            let (in_suite, pass) = (seen.clone(), pass.path().to_path_buf());
            rt.on_suite("test-a.sh", move |_| {
                in_suite.lock().unwrap().push(on_record(&pass));
                crate::runtime::ExecOutcome {
                    rc: 0,
                    output: "TAP version 14\n1..1\nok 1 - one\n".into(),
                }
            });
        };
        let (last, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh", "--deadline", "600"],
            "",
            &[
                ("SPIRA_TESTENV_WARM_SLOTS", "1"),
                ("ROUND_PASS_HOME", home.as_str()),
            ],
            &setup,
            &|| {},
        );
        assert!(last.starts_with("VERDICT GREEN ran=1"), "{lines:#?}");
        assert_eq!(
            *seen.lock().unwrap(),
            [vec![(SPARE.to_string(), Some(format!("id-{SPARE}")))]],
            "{lines:#?}"
        );
        assert_eq!(on_record(pass.path()), [], "{lines:#?}");
    }

    #[test_id(tsxtdrb)]
    #[test]
    fn a_unit_that_ends_on_its_own_finds_the_containers_recorded_under_the_name_its_cgroup_gives() {
        use spira_config::session_containers::{owned, register, Who};
        let cgroup = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/spira-dwarf-builder-17.service\n";
        let owner = crate::run::session_owner_in("sp-bt".into(), cgroup).unwrap();
        assert_eq!(
            owner.unit, "spira-dwarf-builder-17.service",
            "spelled as the ExecStopPost's %n"
        );
        let run = testkit::TempDir::new("session-owner-unit");
        register(run.path(), &owner, "spira-batch-aa").unwrap();
        assert_eq!(
            owned(run.path(), Who::Unit("spira-dwarf-builder-17.service")),
            ["spira-batch-aa"]
        );
        let outside =
            crate::run::session_owner_in("sp-bt".into(), "0::/user.slice/session-3.scope\n")
                .unwrap();
        assert_eq!(
            outside.unit, "",
            "a bead bound outside a dwarf unit names no unit"
        );
    }

    /// Runs two suites, `test-a.sh` and `test-b.sh`, with `b_rc` the second's exit code; the
    /// run's last line and the `results.jsonl` it left, if any.
    fn two_suite_run(b_rc: i32, deny: Option<&str>) -> (String, Option<String>) {
        let root_seen = std::sync::Mutex::new(PathBuf::new());
        let setup = |rt: &FakeRuntime, root: &Path| {
            *root_seen.lock().unwrap() = root.to_path_buf();
            rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n");
            rt.suite(
                "test-b.sh",
                b_rc,
                "TAP version 14\n1..2\nok 1 - two\nok 2 - three\n",
            );
        };
        let left = std::cell::RefCell::new(None);
        let after = || {
            *left.borrow_mut() = find_file(&root_seen.lock().unwrap().join("run"), "results.jsonl")
                .map(|p| fs::read_to_string(p).unwrap())
        };
        let csv = "test-a.sh,test-b.sh";
        let (last, ..) = run_flags_rt(
            "none",
            csv,
            deny,
            None,
            &["--suites", csv],
            "",
            &[],
            &setup,
            &after,
        );
        (last, left.into_inner())
    }

    /// Whether a run of one green suite, marked as a round's, left a `round` row; `prebuilt`
    /// hands it `--artifacts`.
    fn round_run_leaves_a_round_row(prebuilt: bool) -> bool {
        let bins = testkit::TempDir::new("testenv-prebuilt");
        for name in crate::prebuilt::FLOOR {
            testkit::write_exe(bins.join(name), "#!/bin/sh\n");
        }
        let dir = bins.path().display().to_string();
        let mut flags = vec!["--suites", "test-a.sh"];
        if prebuilt {
            flags.extend(["--artifacts", dir.as_str()]);
        }
        let root_seen = std::sync::Mutex::new(PathBuf::new());
        let setup = |rt: &FakeRuntime, root: &Path| {
            *root_seen.lock().unwrap() = root.to_path_buf();
            rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n");
        };
        let row = std::cell::Cell::new(false);
        let after =
            || row.set(find_file(&root_seen.lock().unwrap().join("run"), "round.jsonl").is_some());
        let (last, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &flags,
            "",
            &[("SPIRA_ROUND_BATCH_ID", "round-9")],
            &setup,
            &after,
        );
        assert!(last.starts_with("VERDICT GREEN ran=1"), "{lines:#?}");
        row.get()
    }

    /// The last line of a one-suite run whose branch's root `Cargo.toml` does not parse;
    /// `prebuilt` hands it `--artifacts`.
    fn unparseable_manifest_run(prebuilt: bool) -> (String, Vec<String>) {
        let bins = testkit::TempDir::new("testenv-prebuilt");
        for name in crate::prebuilt::FLOOR {
            testkit::write_exe(bins.join(name), "#!/bin/sh\n");
        }
        let dir = bins.path().display().to_string();
        let mut flags = vec!["--suites", "test-a.sh"];
        if prebuilt {
            flags.extend(["--artifacts", dir.as_str()]);
        }
        let setup = |rt: &FakeRuntime, root: &Path| {
            rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n");
            let repo = root.join("repo");
            git(&repo, "git checkout -q topic");
            fs::write(repo.join("Cargo.toml"), "[workspace\n").unwrap();
            git(&repo, "git commit -qam broken && git checkout -q main");
        };
        let (last, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &flags,
            "",
            &[],
            &setup,
            &|| {},
        );
        (last, lines)
    }

    #[test_id(tvt054x)]
    #[test]
    fn a_branch_whose_root_manifest_does_not_parse_faults_with_or_without_artifacts() {
        for prebuilt in [true, false] {
            let (last, lines) = unparseable_manifest_run(prebuilt);
            assert!(
                last.starts_with("VERDICT FAULT rc=2")
                    && last.contains(" reason=workspace-unreadable"),
                "prebuilt={prebuilt}: {lines:#?}"
            );
        }
    }

    #[test_id(th5bhz5)]
    #[test]
    fn a_rounds_prebuilt_run_records_no_build_phase() {
        assert!(
            round_run_leaves_a_round_row(false),
            "positive control: a round's run that builds records its build"
        );
        assert!(!round_run_leaves_a_round_row(true));
    }

    #[test_id(taqqm5l)]
    #[test]
    fn a_green_run_leaves_results_jsonl_with_every_suites_cases() {
        let (last, jsonl) = two_suite_run(0, None);
        assert!(last.starts_with("VERDICT GREEN ran=2"), "{last}");
        let jsonl = jsonl.expect("a green run leaves results.jsonl");
        let rows: Vec<(String, String, String)> = jsonl
            .lines()
            .map(|l| {
                let v: serde_json::Value = serde_json::from_str(l).unwrap();
                let f = |k: &str| v[k].as_str().unwrap().to_string();
                (f("suite"), f("case"), f("status"))
            })
            .collect();
        let want = [
            ("test-a.sh", "one"),
            ("test-b.sh", "two"),
            ("test-b.sh", "three"),
        ];
        assert_eq!(
            rows,
            want.map(|(s, c)| (s.to_string(), c.to_string(), "pass".to_string())),
            "{jsonl}"
        );
    }

    #[test_id(t3gtvv8)]
    #[test]
    fn a_green_run_leaves_a_disabled_suite_a_skip_row_never_a_fail() {
        let (last, jsonl) = two_suite_run(0, Some("disabled\tsuite:test-b.sh\tsp-1\t-\n"));
        assert!(last.starts_with("VERDICT GREEN"), "{last}");
        let jsonl = jsonl.expect("a green run leaves results.jsonl");
        let rows: Vec<serde_json::Value> = jsonl
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(rows.iter().all(|r| r["status"] != "fail"), "{jsonl}");
        let b: Vec<(&str, &str)> = rows
            .iter()
            .filter(|r| r["suite"] == "test-b.sh")
            .map(|r| (r["case"].as_str().unwrap(), r["status"].as_str().unwrap()))
            .collect();
        assert_eq!(b, [("(suite)", "skip")], "{jsonl}");
    }

    #[test_id(te8ok4z)]
    #[test]
    fn a_run_cuts_its_directory_resume_store_to_rounds_keep_trees_and_its_own() {
        let store = testkit::TempDir::new("testenv-resume-bound");
        let repo = store.path().join("repo");
        for n in 0..5 {
            let d = repo.join(format!("stale{n}"));
            fs::create_dir_all(&d).unwrap();
            let at = std::time::UNIX_EPOCH + Duration::from_secs(1000 + n);
            fs::File::open(&d).unwrap().set_modified(at).unwrap();
        }
        let spec = format!("dir:{}", store.path().display());
        let setup = |rt: &FakeRuntime, _: &Path| {
            rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n")
        };
        let keys = [
            ("SPIRA_TESTENV_RESUME", spec.as_str()),
            ("SPIRA_ROUNDS_KEEP", "2"),
        ];
        let (last, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &keys,
            &setup,
            &|| {},
        );
        assert!(last.starts_with("VERDICT GREEN ran=1"), "{lines:#?}");
        let (mut stale, own): (Vec<String>, Vec<String>) = fs::read_dir(&repo)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "inputs")
            .partition(|n| n.starts_with("stale"));
        stale.sort();
        assert_eq!(stale, ["stale3", "stale4"], "{lines:#?}");
        assert_eq!(own.len(), 1, "the run's own tree: {own:?} {lines:#?}");
    }

    struct Toolchain(&'static str);

    impl Builder for Toolchain {
        fn build(&self, _: &Path, _: &str, _: Option<Instant>) -> Result<Duration, BuildError> {
            Ok(Duration::from_millis(1))
        }
        fn toolchain(&self, _: &Path) -> Option<String> {
            Some(self.0.to_string())
        }
    }

    /// What one resume-store run varies: the environment keys, the executables handed to
    /// `--artifacts` (name content), the toolchain, the daemon, and whether the tree changed.
    struct ResumeRun<'a> {
        attempt: &'a str,
        env: Vec<(&'a str, &'a str)>,
        bins: Option<&'a str>,
        toolchain: &'static str,
        backend: Option<spira_config::container_backend::Backend>,
        new_tree: bool,
        unit_crates: Option<&'a str>,
        pass: Option<&'a str>,
    }

    impl<'a> ResumeRun<'a> {
        fn first() -> Self {
            ResumeRun {
                attempt: "1",
                env: vec![],
                bins: None,
                toolchain: "rustc 1",
                backend: None,
                new_tree: false,
                unit_crates: None,
                pass: None,
            }
        }
        fn again(mut self) -> Self {
            self.attempt = "2";
            self
        }
    }

    /// Whether the run reported its suite `resumed`, against the directory store at `store`.
    fn resumed_in(store: &Path, run: &ResumeRun) -> bool {
        resumed_line(store, run).is_some()
    }

    /// The line a run said of its resumed suite, against the directory store at `store`.
    fn resumed_line(store: &Path, run: &ResumeRun) -> Option<String> {
        let spec = format!("dir:{}", store.display());
        let mut env = vec![("SPIRA_TESTENV_RESUME", spec.as_str())];
        match run.pass {
            Some(pass) => env.push((crate::resume::PASS_ENV, pass)),
            None => env.extend([("GITHUB_RUN_ID", "77"), ("GITHUB_RUN_ATTEMPT", run.attempt)]),
        }
        env.extend(run.env.iter().copied());
        let bins = testkit::TempDir::new("testenv-resume-bins");
        let suite = if run.unit_crates.is_some() {
            "unit-tests.sh"
        } else {
            "test-a.sh"
        };
        let mut flags = vec!["--suites", suite];
        if let Some(crates) = run.unit_crates {
            flags.extend(["--crates", crates]);
        }
        let dir = bins.path().display().to_string();
        if let Some(content) = run.bins {
            for name in crate::prebuilt::FLOOR {
                testkit::write_exe(bins.join(name), &format!("#!/bin/sh\n# {content}\n"));
            }
            flags.extend(["--artifacts", dir.as_str()]);
        }
        let setup = |rt: &FakeRuntime, root: &Path| {
            rt.suite(suite, 0, "TAP version 14\n1..1\nok 1 - one\n");
            *rt.backend.lock().unwrap() = run.backend.clone();
            if run.new_tree {
                let repo = root.join("repo");
                git(&repo, "git checkout -q topic");
                fs::write(repo.join("c/src/lib.rs"), "// another tree\n").unwrap();
                git(&repo, "git commit -qam other && git checkout -q main");
            }
        };
        let (last, _, _, lines) = run_flags_built(
            "none",
            suite,
            None,
            None,
            &flags,
            if run.unit_crates.is_some() { "x" } else { "" },
            &env,
            &setup,
            &|| {},
            &Toolchain(run.toolchain),
        );
        assert!(last.starts_with("VERDICT GREEN"), "{lines:#?}");
        lines.iter().find(|l| l.contains("resumed:")).cloned()
    }

    /// A first run, then `second` against the same store; whether `second` resumed.
    fn second_resumes(first: ResumeRun, second: ResumeRun) -> bool {
        let store = testkit::TempDir::new("testenv-resume-key");
        assert!(
            !resumed_in(store.path(), &first),
            "the first run has nothing to resume"
        );
        resumed_in(store.path(), &second)
    }

    #[test_id(tz4p5k1)]
    #[test]
    fn a_suite_that_passed_is_resumed_when_nothing_that_decides_it_changed() {
        assert!(second_resumes(
            ResumeRun::first(),
            ResumeRun::first().again()
        ));
    }

    #[test_id(t72ev7e)]
    #[test]
    fn a_unit_tier_pass_is_not_reused_for_another_crate_selection() {
        let unit = |crates| ResumeRun {
            unit_crates: Some(crates),
            ..ResumeRun::first()
        };
        assert!(second_resumes(unit("c"), unit("c").again()));
        assert!(!second_resumes(unit("c"), unit("c,d").again()));
    }

    fn under_pass(pass: &'static str) -> ResumeRun<'static> {
        ResumeRun {
            pass: Some(pass),
            ..ResumeRun::first()
        }
    }

    #[test_id(tsewp64)]
    #[test]
    fn a_replacement_pass_skips_the_suite_a_lost_pass_passed_and_names_that_pass() {
        let store = testkit::TempDir::new("testenv-resume-pass");
        assert!(resumed_line(store.path(), &under_pass("b.p1")).is_none());
        let said = resumed_line(store.path(), &under_pass("b.p2")).expect("resumed");
        assert!(said.contains("passed in pass b.p1"), "{said}");
        assert!(resumed_in(store.path(), &under_pass("b.p1")));
    }

    #[test_id(t55w6ft)]
    #[test]
    fn a_replacement_pass_reruns_the_suite_after_a_changed_tree_or_fixture_profile() {
        let again = |tweak: fn(&mut ResumeRun<'static>)| {
            let mut second = under_pass("b.p2");
            tweak(&mut second);
            second_resumes(under_pass("b.p1"), second)
        };
        assert!(again(|_| {}));
        assert!(!again(|r| r.new_tree = true));
        assert!(!again(|r| r.env.push(("SPIRA_TESTENV_NETWORK", "offline"))));
        assert!(!again(|r| r
            .env
            .push(("SPIRA_TESTENV_FIXTURE_SECURITY", "--cap-drop=ALL"))));
    }

    #[test_id(tc8s8gr)]
    #[test]
    fn a_record_naming_no_pass_is_not_used_by_a_pass() {
        assert!(!second_resumes(ResumeRun::first(), under_pass("b.p2")));
    }

    #[test_id(tkmcj51)]
    #[test]
    fn a_changed_tree_runs_the_suite_again() {
        let mut second = ResumeRun::first().again();
        second.new_tree = true;
        assert!(!second_resumes(ResumeRun::first(), second));
    }

    #[test_id(t3yk20l)]
    #[test]
    fn another_network_profile_runs_the_suite_again() {
        let mut second = ResumeRun::first().again();
        second.env.push(("SPIRA_TESTENV_NETWORK", "offline"));
        assert!(!second_resumes(ResumeRun::first(), second));
    }

    #[test_id(tds3t5l)]
    #[test]
    fn another_fixture_security_profile_runs_the_suite_again() {
        let mut second = ResumeRun::first().again();
        second
            .env
            .push(("SPIRA_TESTENV_FIXTURE_SECURITY", "--cap-drop=ALL"));
        assert!(!second_resumes(ResumeRun::first(), second));
    }

    #[test_id(tk8va76)]
    #[test]
    fn another_container_backend_runs_the_suite_again() {
        let mut second = ResumeRun::first().again();
        second.backend = Some(spira_config::container_backend::Backend::Docker {
            endpoint: "unix:///run/docker.sock".into(),
        });
        assert!(!second_resumes(ResumeRun::first(), second));
    }

    fn round(
        bins: &'static str,
        toolchain: &'static str,
        attempt: &'static str,
    ) -> ResumeRun<'static> {
        ResumeRun {
            attempt,
            env: vec![("SPIRA_ROUND_BATCH_ID", "round-9")],
            bins: Some(bins),
            toolchain,
            backend: None,
            new_tree: false,
            unit_crates: None,
            pass: None,
        }
    }

    #[test_id(tnsksd1)]
    #[test]
    fn two_round_passes_over_one_tree_and_toolchain_share_a_record_whatever_their_bytes() {
        assert!(second_resumes(
            round("one", "rustc 1", "1"),
            round("two", "rustc 1", "2")
        ));
    }

    #[test_id(tb7b98n)]
    #[test]
    fn a_round_pass_with_another_toolchain_does_not_share_a_record() {
        assert!(!second_resumes(
            round("one", "rustc 1", "1"),
            round("one", "rustc 2", "2")
        ));
    }

    #[test_id(t9hht54)]
    #[test]
    fn executables_that_differ_in_bytes_do_not_share_a_record_outside_a_round_pass() {
        let plain = |bins: &'static str, attempt: &'static str| ResumeRun {
            env: vec![],
            ..round(bins, "rustc 1", attempt)
        };
        assert!(!second_resumes(plain("one", "1"), plain("two", "2")));
        assert!(second_resumes(plain("one", "1"), plain("one", "2")));
    }

    #[test_id(th9xjrn)]
    #[test]
    fn a_run_without_a_resume_store_writes_nothing_and_runs_every_suite() {
        let none = testkit::TempDir::new("testenv-resume-none");
        let (last, _, _, lines) = run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &[("GITHUB_RUN_ATTEMPT", "2")],
            &|rt: &FakeRuntime, _: &Path| {
                rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n")
            },
            &|| {},
        );
        assert!(last.starts_with("VERDICT GREEN ran=1"), "{lines:#?}");
        assert!(!lines.iter().any(|l| l.contains("resume")), "{lines:#?}");
        assert_eq!(fs::read_dir(none.path()).unwrap().count(), 0);
    }

    #[test_id(timr1qi)]
    #[test]
    fn a_red_run_leaves_results_jsonl_to_gate_diag() {
        let (last, jsonl) = two_suite_run(1, None);
        assert!(last.starts_with("VERDICT RED"), "{last}");
        assert_eq!(
            jsonl, None,
            "no gate-diag runs here, so testenv itself wrote none"
        );
    }

    fn deadline_run(bead: &str, flags: &[&str]) -> (Vec<String>, Vec<String>) {
        let mut env = vec![("SPIRA_TESTENV_SUITE_CAP", "600")];
        if !bead.is_empty() {
            env.push(("SPIRA_WORK_BEAD_ID", bead));
        }
        let mut all = vec!["--suites", "test-a.sh"];
        all.extend(flags);
        let (_, left, _, lines) = run_flags_env("unit", "test-a.sh", None, None, &all, "", &env);
        (left, lines)
    }

    #[test_id(td8uaax)]
    #[test]
    fn a_builder_run_with_a_deadline_above_the_suite_cap_is_refused_before_any_slot() {
        let (left, lines) = deadline_run("sp-x", &["--deadline", "3000"]);
        assert!(lines.iter().any(|l| l.contains("VERDICT FAULT rc=2") && l.contains("reason=deadline-over-cap")), "{lines:?}");
        assert_eq!(
            left,
            ["slot.1"],
            "only the planted holder's lease may exist"
        );
    }

    #[test_id(tdrxb6s)]
    #[test]
    fn the_refusal_names_the_bead_the_deadline_the_cap_and_the_way_through() {
        let msg = builder_deadline_refusal(Some(3000), 600, Some("sp-x".into())).unwrap();
        for want in [
            "--deadline 3000",
            "600s",
            "sp-x",
            "drop --deadline",
            "no SPIRA_WORK_BEAD_ID",
        ] {
            assert!(msg.contains(want), "{want}: {msg}");
        }
    }

    #[test_id(tjutywm)]
    #[test]
    fn a_builder_deadline_at_the_cap_or_none_and_a_non_builder_deadline_are_not_refused() {
        for (deadline, bead) in [
            (Some(600), Some("sp-x")),
            (None, Some("sp-x")),
            (Some(3000), Some("")),
            (Some(3000), None),
        ] {
            let refusal = builder_deadline_refusal(deadline, 600, bead.map(Into::into));
            assert_eq!(refusal, None, "{deadline:?} {bead:?}");
        }
    }

    #[test_id(thbo8zs)]
    #[test]
    fn a_share_publish_call_merges_the_kept_share_and_runs_no_container_and_no_verdict() {
        let root = testkit::TempDir::new("testenv-share-publish");
        let (repo, harness, owner) = (root.join("repo"), root.join("harness"), root.join("owner"));
        for d in [&repo.join(".spira"), &harness.join("spira"), &owner] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            repo.join(".spira/testenv.toml"),
            "image = \"i\"\n[tier.gate]\nargv = [\"x\"]\n",
        )
        .unwrap();
        fs::write(repo.join("f"), "1").unwrap();
        git(&repo, "git init -q -b main && git add . && git commit -qm base && git checkout -qb topic && echo 2 > f && git add . && git commit -qm topic && git checkout -q main");
        let env: HashMap<String, String> = [
            ("SPIRA_RUN", root.join("run").display().to_string()),
            ("SPIRA_TESTENV_WARM_SLOTS", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0".into()),
            ("SPIRA_TESTENV_MAX_RUNS", "99".into()),
            ("TESTENV_SUITES_AT_ONCE", "2".into()),
            ("CARGO_BUILD_JOBS", "4".into()),
            ("SPIRA_TEST_PAR", "4".into()),
            ("HOME", root.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let lines = std::sync::Mutex::new(vec![]);
        let envf = |k: &str| env.get(k).cloned();
        let out = |l: &str| lines.lock().unwrap().push(l.to_string());
        let sleep = |_: Duration| {};
        let rt = FakeRuntime::new();
        let exe = root.join("runner-exe");
        fs::write(&exe, b"runner").unwrap();
        let deps = Deps {
            rt: &rt,
            tier_host: &crate::fixture::fake::NO_HOST,
            builder: &NoBuild,
            harness: Harness {
                root: harness.clone(),
            },
            env: &envf,
            config: None,
            repo_root: &|_| None,
            policy: &|_| Ok(None),
            settings: test_settings(&env),
            stdin: &String::new,
            out: &out,
            owner_dir: owner.clone(),
            cwd: root.to_path_buf(),
            runner_identity: b"runner-v1".to_vec(),
            warm_refill: &|_, _, _| {},
            spawn_sweep: &|_| {},
            runner_exe: exe,
            sleep: &sleep,
        };
        let call = |flag: &str| {
            let argv: Vec<String> = [flag, "g", "topic"]
                .iter()
                .map(|s| s.to_string())
                .chain([repo.display().to_string()])
                .collect();
            execute(parse(&argv).unwrap(), &deps)
        };
        assert_eq!(call("--share-keep"), 0, "{:?}", lines.lock().unwrap());
        let share = root.join("run/foreign-cache/repo/runs/share-g");
        assert!(share.join("upper").is_dir(), "{:?}", lines.lock().unwrap());
        fs::write(share.join("upper/built.o"), "x").unwrap();
        let (calls, seen) = (
            rt.once_calls.lock().unwrap().len(),
            lines.lock().unwrap().len(),
        );
        assert_eq!(call("--share-publish"), 0);
        assert_eq!(
            rt.once_calls.lock().unwrap().len(),
            calls,
            "no container ran"
        );
        let after = lines.lock().unwrap()[seen..].to_vec();
        assert!(after.iter().all(|l| !l.starts_with("VERDICT")), "{after:?}");
        assert!(
            root.join("run/foreign-cache/repo/target/built.o").exists(),
            "{after:?}"
        );
        assert!(!share.exists());
        let seen = lines.lock().unwrap().len();
        assert_eq!(
            call("--share-publish"),
            0,
            "a share already published is not a failure"
        );
        let again = lines.lock().unwrap()[seen..].join("\n");
        assert!(again.contains("not found: nothing to publish"), "{again}");
    }

    struct ForeignRun {
        root: testkit::TempDir,
        seen: String,
        calls: Vec<crate::runtime::RunRequest>,
        deny_file: PathBuf,
    }

    impl ForeignRun {
        fn results(&self) -> PathBuf {
            fs::read_dir(self.root.join("run/batch-results"))
                .unwrap()
                .flatten()
                .next()
                .expect("a results dir")
                .path()
        }
    }

    /// A run of tier `gate`, declared with `tier_extra` lines, over a foreign repository, handed
    /// `deny` as its deny-list file. Real git: `execute` resolves and checks out the tree itself.
    fn foreign_run(name: &str, tier_extra: &str, deny: Option<&str>) -> ForeignRun {
        foreign_run_env(name, tier_extra, deny, &[])
    }

    fn foreign_run_env(
        name: &str,
        tier_extra: &str,
        deny: Option<&str>,
        more_env: &[(&str, &str)],
    ) -> ForeignRun {
        foreign_run_on(
            name,
            tier_extra,
            deny,
            more_env,
            &crate::fixture::fake::NO_HOST,
        )
    }

    /// A repository with the harness's own `spira/` suite directory and no declaration of its own.
    const FIXTURE_REPO: &str = "<fixture repo>";

    fn foreign_run_on(
        name: &str,
        tier_extra: &str,
        deny: Option<&str>,
        more_env: &[(&str, &str)],
        host: &dyn crate::tierhost::TierHost,
    ) -> ForeignRun {
        foreign_run_full(
            name,
            tier_extra,
            deny,
            more_env,
            host,
            &|_| Ok(None),
            &["--suites", "gate"],
        )
    }

    fn foreign_run_full(
        name: &str,
        tier_extra: &str,
        deny: Option<&str>,
        more_env: &[(&str, &str)],
        host: &dyn crate::tierhost::TierHost,
        policy: &PolicyReader,
        flags: &[&str],
    ) -> ForeignRun {
        let rt = FakeRuntime::new();
        let mut run = foreign_run_via(name, tier_extra, deny, more_env, host, policy, flags, &rt);
        run.calls = rt.once_calls.lock().unwrap().clone();
        run
    }

    #[allow(clippy::too_many_arguments)]
    fn foreign_run_via(
        name: &str,
        tier_extra: &str,
        deny: Option<&str>,
        more_env: &[(&str, &str)],
        host: &dyn crate::tierhost::TierHost,
        policy: &PolicyReader,
        flags: &[&str],
        rt: &dyn ContainerRuntime,
    ) -> ForeignRun {
        let root = testkit::TempDir::new(name);
        let (repo, harness, owner) = (root.join("repo"), root.join("harness"), root.join("owner"));
        for d in [&repo.join(".spira"), &harness.join("spira"), &owner] {
            fs::create_dir_all(d).unwrap();
        }
        if tier_extra == FIXTURE_REPO {
            fs::remove_dir_all(repo.join(".spira")).unwrap();
            fs::create_dir_all(repo.join("spira")).unwrap();
            fs::write(repo.join("spira/test-a.sh"), "").unwrap();
        } else {
            fs::write(
                repo.join(".spira/testenv.toml"),
                format!("image = \"i\"\n[tier.gate]\nargv = [\"x\"]\n{tier_extra}"),
            )
            .unwrap();
        }
        fs::write(repo.join("f"), "1").unwrap();
        git(&repo, "git init -q -b main && git add . && git commit -qm base && git checkout -qb topic && echo 2 > f && git add . && git commit -qm topic && git checkout -q main");
        let deny_file = root.join("deny-list");
        let mut env: HashMap<String, String> = [
            ("SPIRA_RUN", root.join("run").display().to_string()),
            ("SPIRA_TESTENV_WARM_SLOTS", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0".into()),
            ("SPIRA_TESTENV_MAX_RUNS", "99".into()),
            ("TESTENV_SUITES_AT_ONCE", "2".into()),
            ("CARGO_BUILD_JOBS", "4".into()),
            ("SPIRA_TEST_PAR", "4".into()),
            (
                gate::tier::EVENTS_ENV,
                root.join("handed.events").display().to_string(),
            ),
            ("HOME", root.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .chain(more_env.iter().map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
        if let Some(text) = deny {
            fs::write(&deny_file, text).unwrap();
            env.insert(
                "SPIRA_TEST_DENY_LIST".into(),
                deny_file.display().to_string(),
            );
        }
        let lines = std::sync::Mutex::new(vec![]);
        let envf = |k: &str| env.get(k).cloned();
        let out = |l: &str| lines.lock().unwrap().push(l.to_string());
        let sleep = |_: Duration| {};
        let exe = root.join("runner-exe");
        fs::write(&exe, b"runner").unwrap();
        let deps = Deps {
            rt,
            tier_host: host,
            builder: &NoBuild,
            harness: Harness {
                root: harness.clone(),
            },
            env: &envf,
            config: None,
            repo_root: &|_| None,
            policy,
            settings: test_settings(&env),
            stdin: &String::new,
            out: &out,
            owner_dir: owner.clone(),
            cwd: root.to_path_buf(),
            runner_identity: b"runner-v1".to_vec(),
            warm_refill: &|_, _, _| {},
            spawn_sweep: &|_| {},
            runner_exe: exe,
            sleep: &sleep,
        };
        let argv: Vec<String> = flags
            .iter()
            .chain(&["topic"])
            .map(|s| s.to_string())
            .chain([repo.display().to_string()])
            .collect();
        execute(parse(&argv).unwrap(), &deps);
        let seen = lines.lock().unwrap().join("\n");
        ForeignRun {
            root,
            seen,
            calls: Vec::new(),
            deny_file,
        }
    }

    use crate::docker::scripted::{self, Scripted, Tier};

    /// A run of tier `gate` (and any tiers `extra` declares) through `execute` on a scripted
    /// Docker daemon; the fake runtime of the other tests is not present.
    fn docker_run(name: &str, s: &Arc<Scripted>, extra: &str, suites: &str) -> ForeignRun {
        let rt = crate::docker::Docker::with_cli(s.clone());
        foreign_run_via(
            name,
            extra,
            None,
            &[],
            &crate::fixture::fake::NO_HOST,
            &|_| Ok(None),
            &["--suites", suites],
            &rt,
        )
    }

    fn tier_state(run: &ForeignRun) -> String {
        run.seen.clone()
    }

    #[test_id(tdkrrun)]
    #[test]
    fn on_docker_a_passing_tier_is_green_and_a_failing_one_red_and_only_the_daemon_is_called() {
        let _env = testkit::env(&[("DOCKER_HOST", Some("unix:///elsewhere.sock"))]);
        for (rc, verdict) in [(0, "VERDICT GREEN"), (1, "VERDICT RED")] {
            let s = Scripted::new();
            s.with(|d| {
                d.tiers.insert("gate".into(), Tier::Exit(rc));
            });
            let run = docker_run(&format!("testenv-docker-run-{rc}"), &s, "", "gate");
            assert!(run.seen.contains(verdict), "rc {rc}: {}", run.seen);
            assert!(s.called(&["create"]) && s.called(&["start", "-a"]));
            assert!(s.container_names().is_empty(), "{:?}", s.container_names());
            assert_eq!(
                crate::util::PODMAN_COMMANDS.load(Ordering::SeqCst),
                0,
                "podman is never called"
            );
        }
    }

    #[test_id(tdkrrec)]
    #[test]
    fn a_docker_runs_results_hold_the_backend_daemon_and_image_of_the_check_and_of_each_tier() {
        let s = Scripted::new();
        let run = docker_run("testenv-docker-record", &s, "", "gate");
        let read = |f: &str| -> serde_json::Value {
            serde_json::from_str(&fs::read_to_string(run.results().join(f)).unwrap()).unwrap()
        };
        let check = read("container-backend.check.json");
        let tier = read("gate.container-backend.json");
        for rec in [&check, &tier] {
            assert_eq!(rec["backend"], "docker");
            assert_eq!(rec["endpoint"], scripted::ENDPOINT);
            assert_eq!(rec["daemon_id"], scripted::identity());
        }
        assert_eq!(check["images"]["i"], "sha256:aaaa");
        assert_eq!(tier["image_id"], "sha256:aaaa");
    }

    #[test_id(tdkrdif)]
    #[test]
    fn a_docker_tier_on_another_image_than_the_check_found_is_a_container_backend_fault() {
        let s = Scripted::new();
        s.with(|d| d.create_reports_image = Some("sha256:ffff".into()));
        let run = docker_run("testenv-docker-differs", &s, "", "gate");
        assert!(
            run.seen.contains("VERDICT FAULT rc=2")
                && run.seen.contains("reason=container-backend"),
            "{}",
            run.seen
        );
        assert!(!run.seen.contains("VERDICT RED"), "{}", run.seen);
        assert!(!s.called(&["start"]), "the tier never started");
    }

    #[test_id(tdkrunf)]
    #[test]
    fn an_unfit_docker_backend_ends_the_run_as_a_container_backend_fault_and_starts_nothing() {
        let s = Scripted::new();
        s.with(|d| d.info["SecurityOptions"] = serde_json::json!(["name=seccomp"]));
        let run = docker_run("testenv-docker-unfit", &s, "", "gate");
        assert!(
            run.seen.contains("VERDICT FAULT rc=2")
                && run.seen.contains("reason=container-backend"),
            "{}",
            run.seen
        );
        assert!(!s.called(&["create"]) && !s.called(&["volume", "create"]));
    }

    #[test_id(tdkrend)]
    #[test]
    fn docker_tiers_end_as_podmans_do_and_a_timed_out_tier_leaves_nothing_of_its_own_and_none_of_anothers_gone(
    ) {
        let extra = "timeout = 5\n[tier.second]\nargv = [\"y\"]\n";
        for (tier, reason) in [
            (Tier::Timeout, "VERDICT RED"),
            (Tier::Deadline, "reason=deadline-suites"),
            (Tier::Cancelled, "reason=cancelled"),
            (Tier::Exit(125), "reason=container-run"),
            (Tier::LosesTheDaemon, "reason=container-run"),
        ] {
            let s = Scripted::new();
            s.with(|d| {
                d.tiers.insert("gate".into(), tier.clone());
                d.containers.push(scripted::Ctr {
                    name: "other".into(),
                    owner: format!("{}=other", crate::docker::OWNER_LABEL),
                    image_id: "x".into(),
                    exit: 0,
                });
                d.volumes.push((
                    "other-vol".into(),
                    format!("{}=other", crate::docker::OWNER_LABEL),
                ));
            });
            let run = docker_run("testenv-docker-ends", &s, extra, "gate,second");
            assert!(run.seen.contains(reason), "{tier:?}: {}", run.seen);
            if tier != Tier::LosesTheDaemon {
                assert!(
                    s.daemon
                        .lock()
                        .unwrap()
                        .starts
                        .iter()
                        .any(|(n, _)| n.ends_with("-second")),
                    "{tier:?}: the second tier ran: {}",
                    run.seen
                );
            }
            if tier == Tier::Timeout {
                assert!(
                    s.daemon
                        .lock()
                        .unwrap()
                        .starts
                        .iter()
                        .any(|(n, t)| n.ends_with("-gate") && *t == Some(Duration::from_secs(5))),
                    "the tier's timeout reached the client"
                );
            }
            if tier != Tier::LosesTheDaemon {
                assert_eq!(s.container_names(), ["other"], "{tier:?}");
                assert_eq!(s.daemon.lock().unwrap().volumes.len(), 1, "{tier:?}");
            }
            let cache = spira_config::foreign_cache::root(&run.root.join("run"));
            assert!(
                crate::foreign::run_dirs(&cache).is_empty(),
                "{tier:?}: {:?}",
                crate::foreign::run_dirs(&cache)
            );
            let _ = tier_state(&run);
        }
    }

    #[test_id(tdkrbnd)]
    #[test]
    fn a_docker_tier_has_its_self_ending_bound_with_no_testenv_left_to_apply_it() {
        let s = Scripted::new();
        docker_run("testenv-docker-bound", &s, "timeout = 40\n", "gate");
        let dogs = s.daemon.lock().unwrap().watchdogs.clone();
        assert_eq!(dogs.len(), 1, "{dogs:?}");
        assert!(dogs[0].0.ends_with("-gate"));
        assert_eq!(
            dogs[0].1,
            Duration::from_secs(40) + crate::runtime::CONTAINER_END_GRACE
        );
    }

    #[test_id(tdkrsel)]
    #[test]
    fn a_docker_tier_request_carries_the_pids_limit_and_none_of_what_is_not_added() {
        let s = Scripted::new();
        docker_run("testenv-docker-limits", &s, "", "gate");
        let create = s.calls().into_iter().find(|c| c[0] == "create").unwrap();
        let at = |f: &str| {
            create
                .iter()
                .position(|x| x == f)
                .map(|i| create[i + 1].clone())
        };
        let want = test_settings(&HashMap::new()).pids_limit.to_string();
        assert_eq!(at("--pids-limit"), Some(want));
        assert_eq!(at("--cpus"), None);
        for banned in [
            "--privileged",
            "--cap-add",
            "--network",
            "--net",
            "--security-opt",
            "--pid",
        ] {
            assert!(!create.iter().any(|x| x == banned), "{banned}: {create:?}");
        }
        assert!(!create.iter().any(|x| x.contains("docker.sock")));
    }

    fn policy_of(text: &str) -> spira_config::check_policy::CheckPolicy {
        spira_config::check_policy::CheckPolicy::parse("repo", text).unwrap()
    }

    fn policy_run(
        name: &str,
        policy: Result<Option<spira_config::check_policy::CheckPolicy>, String>,
        flags: &[&str],
    ) -> ForeignRun {
        foreign_run_full(
            name,
            "",
            None,
            &[],
            &crate::fixture::fake::NO_HOST,
            &move |_| policy.clone(),
            flags,
        )
    }

    const TWO_CHECKS: &str = "[[check]]\nname = \"reg\"\nargv = [\"registered\"]\nimage = \"i\"\n[[check]]\nname = \"plain\"\nargv = [\"plain\"]\nimage = \"i\"\n";

    #[test_id(tuxz6an)]
    #[test]
    fn a_bare_run_in_a_repository_with_a_policy_runs_its_registered_checks_not_the_trees_tiers() {
        let run = policy_run("testenv-policy-bare", Ok(Some(policy_of(TWO_CHECKS))), &[]);
        let mut argv: Vec<_> = run.calls.iter().map(|c| c.argv.join(" ")).collect();
        argv.sort();
        assert_eq!(argv, ["plain", "registered"], "{}", run.seen);
        assert!(run.seen.contains("VERDICT GREEN"), "{}", run.seen);
    }

    #[test_id(t9bqpkd)]
    #[test]
    fn suites_names_a_registered_check_and_the_trees_own_tier_is_unknown() {
        let one = policy_run(
            "testenv-policy-one",
            Ok(Some(policy_of(TWO_CHECKS))),
            &["--suites", "reg"],
        );
        assert_eq!(one.calls.len(), 1, "{}", one.seen);
        assert_eq!(one.calls[0].argv, ["registered"]);
        let tree = policy_run(
            "testenv-policy-tree",
            Ok(Some(policy_of(TWO_CHECKS))),
            &["--suites", "gate"],
        );
        assert!(
            tree.calls.is_empty() && tree.seen.contains("unknown-suite"),
            "{}",
            tree.seen
        );
    }

    #[test_id(tghj8iu)]
    #[test]
    fn a_policy_that_cannot_be_read_runs_nothing_and_never_falls_back_to_the_tree() {
        let run = policy_run(
            "testenv-policy-unreadable",
            Err("surprise".into()),
            &["--suites", "gate"],
        );
        assert!(run.calls.is_empty(), "{}", run.seen);
        assert!(
            run.seen.contains("surprise") && run.seen.contains("reason=policy"),
            "{}",
            run.seen
        );
    }

    fn fixture_policy(path: &Path, digest: &str) -> spira_config::check_policy::CheckPolicy {
        policy_of(&format!(
            "{TWO_CHECKS_WITH_FIXTURE}[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
            path.display()
        ))
    }

    const TWO_CHECKS_WITH_FIXTURE: &str = "[[check]]\nname = \"reg\"\nargv = [\"registered\"]\nimage = \"i\"\nfixtures = [\"data\"]\n[[check]]\nname = \"plain\"\nargv = [\"plain\"]\nimage = \"i\"\n";

    #[test_id(tr2ec4o)]
    #[test]
    fn a_fixture_of_another_digest_is_a_fault_naming_it_and_no_check_starts() {
        let d = testkit::TempDir::new("testenv-policy-fixture-bad");
        fs::write(d.join("data"), "content").unwrap();
        let wrong = "1".repeat(64);
        let run = policy_run(
            "testenv-policy-bad-digest",
            Ok(Some(fixture_policy(&d.join("data"), &wrong))),
            &[],
        );
        let actual = spira_config::check_policy::digest_path(&d.join("data")).unwrap();
        assert!(run.calls.is_empty(), "{}", run.seen);
        assert!(
            run.seen.contains("fixture data")
                && run.seen.contains(&wrong)
                && run.seen.contains(&actual),
            "{}",
            run.seen
        );
        assert!(run.seen.contains("reason=fixture"), "{}", run.seen);
    }

    #[test_id(tm0w5fd)]
    #[test]
    fn a_matching_fixture_is_mounted_read_only_into_the_check_that_names_it_alone() {
        let d = testkit::TempDir::new("testenv-policy-fixture-ok");
        fs::write(d.join("data"), "content").unwrap();
        let digest = spira_config::check_policy::digest_path(&d.join("data")).unwrap();
        let run = policy_run(
            "testenv-policy-ok-digest",
            Ok(Some(fixture_policy(&d.join("data"), &digest))),
            &[],
        );
        let named = run.calls.iter().find(|c| c.argv == ["registered"]).unwrap();
        let other = run.calls.iter().find(|c| c.argv == ["plain"]).unwrap();
        let at = format!("{}/data", system_paths::guest::FOREIGN_FIXTURES);
        assert_eq!(named.ro_mounts, [(d.join("data"), at.clone())]);
        assert!(named.env.contains(&("SPIRA_FIXTURE_DATA".to_string(), at)));
        assert!(!named.mounts.iter().any(|(h, _)| *h == d.join("data")));
        assert!(
            other.ro_mounts.is_empty() && other.env.iter().all(|(k, _)| k != "SPIRA_FIXTURE_DATA")
        );
    }

    const OFFLINE: &str = "isolation = \"offline\"\n[[check]]\nname = \"reg\"\nargv = [\"registered\"]\nimage = \"i@sha256:1111111111111111111111111111111111111111111111111111111111111111\"\n";

    fn offline_run(name: &str, rt: &FakeRuntime, flags: &[&str]) -> ForeignRun {
        foreign_run_via(
            name,
            "",
            Some(""),
            &[],
            &crate::fixture::fake::NO_HOST,
            &|_| Ok(Some(policy_of(OFFLINE))),
            flags,
            rt,
        )
    }

    #[test_id(t2c2t2g)]
    #[test]
    fn a_profiled_check_writes_to_a_private_checkout_of_the_commit_that_is_gone_after_the_run() {
        let rt = FakeRuntime::new();
        let seen: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let during = seen.clone();
        *rt.on_run_once.lock().unwrap() = Some(Box::new(move |req| {
            let git = |args: &str| {
                let args: Vec<_> = args.split(' ').collect();
                crate::util::git(&req.mount, &args).unwrap()
            };
            during.lock().unwrap().extend([
                fs::read_to_string(req.mount.join("f")).unwrap(),
                git("rev-list --all --count HEAD"),
                git("status --porcelain"),
            ]);
            fs::write(req.mount.join("written"), "x").unwrap();
        }));
        let run = offline_run("testenv-offline-checkout", &rt, &[]);
        assert!(run.seen.contains("VERDICT GREEN"), "{}", run.seen);
        let calls = rt.once_calls.lock().unwrap().clone();
        let [req] = &calls[..] else {
            panic!("one check: {calls:?}")
        };
        assert!(req.offline);
        assert!(req.mounts.is_empty() && req.overlays.is_empty(), "{req:?}");
        assert!(
            req.env.iter().all(|(k, _)| !k.starts_with("CARGO_TARGET")
                && k != "CARGO_HOME"
                && k != "SPIRA_TEST_DENY_LIST"),
            "{req:?}"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            ["2\n", "1", ""],
            "the commit under test, alone and clean"
        );
        let worktree = run
            .seen
            .lines()
            .find(|l| l.contains("testing topic"))
            .and_then(|l| l.rsplit_once(" at "))
            .map(|(_, p)| PathBuf::from(p))
            .unwrap();
        assert!(
            worktree.join("f").exists(),
            "control: {}",
            worktree.display()
        );
        assert_ne!(req.mount, worktree);
        assert!(!worktree.join("written").exists());
        assert!(!req.mount.exists(), "{}", req.mount.display());
    }

    #[test_id(ta7a3su)]
    #[test]
    fn a_profiled_run_takes_no_share_so_its_checkout_is_removed_even_when_one_is_asked_for() {
        let rt = FakeRuntime::new();
        let run = offline_run("testenv-offline-share", &rt, &["--share-keep", "k"]);
        assert!(run.seen.contains("VERDICT GREEN"), "{}", run.seen);
        let calls = rt.once_calls.lock().unwrap().clone();
        assert!(!calls[0].mount.exists(), "{}", calls[0].mount.display());
        let cache = spira_config::foreign_cache::root(&run.root.join("run"));
        assert!(
            crate::foreign::run_dirs(&cache).is_empty(),
            "{:?}",
            crate::foreign::run_dirs(&cache)
        );
    }

    #[test_id(tsd3xvn)]
    #[test]
    fn a_profiled_run_the_runtime_refuses_is_a_fault_naming_why_and_no_check_starts() {
        let rt = FakeRuntime::new();
        *rt.offline_refusal.lock().unwrap() = Some("the daemon is not rootless".into());
        let run = offline_run("testenv-offline-refused", &rt, &[]);
        assert!(rt.once_calls.lock().unwrap().is_empty(), "{}", run.seen);
        assert!(
            run.seen.contains("reason=container-backend") && !run.seen.contains("VERDICT RED"),
            "{}",
            run.seen
        );
    }

    /// The process umask, held at an operator's restrictive one until dropped. nextest runs each
    /// test in its own process.
    struct Umask(libc::mode_t);

    impl Umask {
        fn set(mask: libc::mode_t) -> Self {
            // SAFETY: umask cannot fail and touches only this process's mask.
            Umask(unsafe { libc::umask(mask) })
        }
    }

    impl Drop for Umask {
        fn drop(&mut self) {
            // SAFETY: as above.
            unsafe { libc::umask(self.0) };
        }
    }

    /// What a check reading every file and creating one meets as a guest identity that is neither
    /// the owner nor the group of the bind sources `args` mounts: only the "other" bits are its.
    fn guest_check(args: &[String], workdir: &str) -> Result<(), String> {
        use std::os::unix::fs::PermissionsExt;
        fn walk(path: &Path, need_dir: u32) -> Result<usize, String> {
            let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
            let need = if meta.is_dir() { need_dir } else { 0o4 };
            if meta.permissions().mode() & need != need {
                return Err(format!("{}: Permission denied", path.display()));
            }
            let mut files = usize::from(meta.is_file());
            if meta.is_dir() {
                for e in fs::read_dir(path).map_err(|e| e.to_string())? {
                    files += walk(&e.map_err(|e| e.to_string())?.path(), need_dir)?;
                }
            }
            Ok(files)
        }
        assert!(
            !args.iter().any(|a| a == "--user"),
            "the identity is the image's own: {args:?}"
        );
        let (mut tracked, mut fixtures) = (false, 0);
        for spec in args.windows(2).filter(|w| w[0] == "-v").map(|w| &w[1]) {
            let mut parts = spec.split(':');
            let (host, at) = (Path::new(parts.next().unwrap()), parts.next().unwrap());
            if at == workdir {
                walk(host, 0o5)?;
                if fs::metadata(host).unwrap().permissions().mode() & 0o2 == 0 {
                    return Err(format!("{}: Permission denied", host.display()));
                }
                tracked = fs::read_to_string(host.join("f")).is_ok();
                fs::write(host.join("written"), "x").map_err(|e| e.to_string())?;
            } else {
                assert!(spec.ends_with(":ro,z"), "{spec}");
                fixtures += walk(host, 0o5)?;
            }
        }
        assert!(tracked && fixtures == 2, "control: {args:?}");
        Ok(())
    }

    const IMAGE: &str = "i@sha256:1111111111111111111111111111111111111111111111111111111111111111";

    /// An offline run whose one check names a directory fixture made under umask 077.
    fn restricted_run(name: &str, rt: &dyn ContainerRuntime) -> ForeignRun {
        let _umask = Umask::set(0o077);
        let d = testkit::TempDir::new(&format!("{name}-fixture"));
        let data = d.join("data");
        fs::create_dir_all(data.join("sub")).unwrap();
        fs::write(data.join("a"), "a").unwrap();
        fs::write(data.join("sub/b"), "b").unwrap();
        let digest = spira_config::check_policy::digest_path(&data).unwrap();
        let text = format!(
            "{OFFLINE}fixtures = [\"data\"]\n[[fixture]]\nname = \"data\"\npath = \"{}\"\nsha256 = \"{digest}\"\n",
            data.display()
        );
        foreign_run_via(
            name,
            "",
            None,
            &[],
            &crate::fixture::fake::NO_HOST,
            &|_| Ok(Some(policy_of(&text))),
            &[],
            rt,
        )
    }

    #[test_id(t1hyq4s)]
    #[test]
    fn a_profiled_podman_check_uses_its_checkout_and_fixture_under_a_restrictive_umask() {
        let rt = FakeRuntime::new();
        let seen: Arc<std::sync::Mutex<Vec<Result<(), String>>>> = Default::default();
        let during = seen.clone();
        let denied = Arc::new(std::sync::Mutex::new(false));
        let failed = denied.clone();
        *rt.on_run_once.lock().unwrap() = Some(Box::new(move |req| {
            let got = guest_check(&crate::runtime::podman_run_args(req), &req.workdir);
            *failed.lock().unwrap() = got.is_err();
            during.lock().unwrap().push(got);
        }));
        let run = restricted_run("testenv-offline-umask-podman", &rt);
        assert_eq!(*seen.lock().unwrap(), [Ok(())], "{}", run.seen);
        assert!(run.seen.contains("VERDICT GREEN"), "{}", run.seen);
    }

    #[test_id(tdv08jb)]
    #[test]
    fn a_profiled_docker_check_uses_its_checkout_and_fixture_under_a_restrictive_umask() {
        let s = Scripted::new();
        let seen: Arc<std::sync::Mutex<Vec<Result<(), String>>>> = Default::default();
        let during = seen.clone();
        s.with(|d| {
            d.images.insert(IMAGE.into(), "sha256:aaaa".into());
            d.on_start = Some(Arc::new(move |create| {
                let at = create.iter().position(|a| a == "-w").unwrap() + 1;
                let got = guest_check(create, &create[at]);
                let rc = i32::from(got.is_err());
                during.lock().unwrap().push(got);
                rc
            }));
        });
        let rt = crate::docker::Docker::with_cli(s.clone());
        let run = restricted_run("testenv-offline-umask-docker", &rt);
        assert_eq!(*seen.lock().unwrap(), [Ok(())], "{}", run.seen);
        assert!(run.seen.contains("VERDICT GREEN"), "{}", run.seen);
    }

    #[test_id(tutealt)]
    #[test]
    fn a_checkout_the_check_cannot_use_is_a_fault_naming_it_and_the_check_never_starts() {
        let s = Scripted::new();
        s.with(|d| {
            d.images.insert(IMAGE.into(), "sha256:aaaa".into());
            d.probe_refusal = Some("cannot open .git/HEAD: Permission denied".into());
            d.tiers.insert("reg".into(), Tier::Exit(1));
        });
        let rt = crate::docker::Docker::with_cli(s.clone());
        let run = restricted_run("testenv-offline-inaccessible", &rt);
        assert!(!s.called(&["create"]), "{:?}", s.calls());
        assert!(
            run.seen.contains("reason=checkout") && !run.seen.contains("VERDICT RED"),
            "{}",
            run.seen
        );
        assert!(
            run.seen
                .contains("cannot open .git/HEAD: Permission denied"),
            "{}",
            run.seen
        );
    }

    #[test_id(tfznlbr)]
    #[test]
    fn a_profiled_checkout_open_to_the_guest_is_closed_to_the_hosts_other_users() {
        use std::os::unix::fs::PermissionsExt;
        let _umask = Umask::set(0o022);
        let rt = FakeRuntime::new();
        let seen: Arc<std::sync::Mutex<Vec<(u32, u32)>>> = Default::default();
        let during = seen.clone();
        *rt.on_run_once.lock().unwrap() = Some(Box::new(move |req| {
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o007;
            let runs = req.mount.ancestors().nth(3).unwrap();
            assert!(runs.ends_with("runs"), "{}", runs.display());
            during.lock().unwrap().push((mode(runs), mode(&req.mount)));
        }));
        let run = offline_run("testenv-offline-sealed", &rt, &[]);
        assert_eq!(*seen.lock().unwrap(), [(0, 7)], "{}", run.seen);
    }

    #[test_id(tblwr9y)]
    #[test]
    fn a_fixture_is_mounted_with_the_read_only_flag() {
        let req = crate::runtime::RunRequest {
            ro_mounts: vec![("host/data".into(), "guest/data".into())],
            ..Default::default()
        };
        let args = crate::runtime::podman_run_args(&req);
        assert!(
            args.contains(&"host/data:guest/data:ro,z".to_string()),
            "{args:?}"
        );
    }

    const NEEDS_PODMAN: &str = "needs = [\"podman\", \"systemd\"]\n";

    #[test_id(tjs15gp)]
    #[test]
    fn a_tier_whose_need_the_host_lacks_is_a_fault_naming_it_and_never_a_red() {
        let host = crate::fixture::fake::FakeHost {
            provides: vec!["systemd".into()],
            rc: 1,
            ..Default::default()
        };
        let run = foreign_run_on("testenv-tier-needs-missing", NEEDS_PODMAN, None, &[], &host);
        assert!(run.seen.contains("VERDICT FAULT rc=2"), "{}", run.seen);
        assert!(run.seen.contains("reason=tier-needs"), "{}", run.seen);
        assert!(!run.seen.contains("VERDICT RED"), "{}", run.seen);
        assert!(
            run.seen.contains("gate: needs podman, which is missing"),
            "{}",
            run.seen
        );
        assert!(
            !run.seen.contains("needs systemd"),
            "only the missing need is named: {}",
            run.seen
        );
        assert!(
            run.seen.contains("remove podman from the tier's needs"),
            "the line says how to get past it: {}",
            run.seen
        );
        assert!(
            host.calls.lock().unwrap().is_empty() && run.calls.is_empty(),
            "nothing started"
        );
    }

    #[test_id(t5str5n)]
    #[test]
    fn a_tier_whose_needs_the_host_gives_runs_there_and_gives_its_own_verdict() {
        for (rc, verdict) in [(0, "VERDICT GREEN"), (1, "VERDICT RED")] {
            let host = crate::fixture::fake::FakeHost {
                provides: vec!["podman".into(), "systemd".into()],
                rc,
                ..Default::default()
            };
            let run = foreign_run_on(
                &format!("testenv-tier-needs-given-{rc}"),
                NEEDS_PODMAN,
                None,
                &[],
                &host,
            );
            assert!(run.seen.contains(verdict), "rc {rc}: {}", run.seen);
            assert!(
                run.calls.is_empty(),
                "the tier never ran in its image: {:?}",
                run.calls
            );
            let calls = host.calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "{}", run.seen);
            assert_eq!(
                (calls[0].0.argv.clone(), calls[0].1.as_str()),
                (vec!["x".to_string()], "repo")
            );
        }
    }

    #[test_id(tjh4rhw)]
    #[test]
    fn a_tier_needing_docker_rootless_reaches_the_host_with_the_round_daemon_in_its_env() {
        let host = crate::fixture::fake::FakeHost {
            provides: vec!["docker-rootless".into()],
            ..Default::default()
        };
        let needs = "needs = [\"docker-rootless\"]\n";
        foreign_run_on("testenv-tier-needs-docker", needs, None, &[], &host);
        let env = host.calls.lock().unwrap()[0].0.env.clone();
        for (k, v) in [
            ("SPIRA_CONTAINER_BACKEND", "docker"),
            ("SPIRA_DOCKER_HOST", system_paths::round_docker_host!()),
        ] {
            assert!(env.contains(&(k.to_string(), v.to_string())), "{env:?}");
        }
    }

    #[test_id(trann9q)]
    #[test]
    fn a_tier_whose_host_fails_is_a_fault_not_a_red() {
        let host = crate::fixture::fake::FakeHost {
            provides: vec!["podman".into(), "systemd".into()],
            rc: crate::foreign::RC_PODMAN,
            ..Default::default()
        };
        let run = foreign_run_on(
            "testenv-tier-needs-host-fault",
            NEEDS_PODMAN,
            None,
            &[],
            &host,
        );
        assert!(
            run.seen.contains("VERDICT FAULT rc=2") && run.seen.contains("reason=tier-host"),
            "{}",
            run.seen
        );
    }

    #[test_id(tjnhyc9)]
    #[test]
    fn a_foreign_tier_run_records_each_tier_status_beside_its_results_and_in_the_file_the_caller_named(
    ) {
        let run = foreign_run("testenv-tier-events", "", None);
        let seen = &run.seen;
        let handed = fs::read_to_string(run.root.join("handed.events")).unwrap_or_default();
        assert_eq!(
            gate::tier::read(&handed),
            [gate::tier::Tier {
                name: "gate".into(),
                status: gate::tier::Status::Ok
            }],
            "{seen}"
        );
        let kept = crate::phase::RunLog::in_dir(&run.results()).load().unwrap();
        assert_eq!(
            kept.suites().get("gate").map(String::as_str),
            Some("ok"),
            "{seen}"
        );
    }

    #[test_id(tj27go8)]
    #[test]
    fn a_foreign_runs_verdict_record_names_its_tiers_and_falls_back_to_bead_id() {
        use spira_otel::logs::Attr;
        let collector = spira_otel::fixture::Collector::start();
        let keys = [
            ("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr()),
            ("BEAD_ID", "sp-other"),
        ];
        let run = foreign_run_env("testenv-foreign-record", "", None, &keys);
        let got = collector.events();
        assert_eq!(got.len(), 1, "{got:?} {}", run.seen);
        assert_eq!(
            got[0].attr("suites"),
            Some(&Attr::Strs(vec!["gate".into()])),
            "{got:?}"
        );
        assert_eq!(
            got[0].attr("bead"),
            Some(&Attr::Str("sp-other".into())),
            "{got:?}"
        );
    }

    const DECLARED_DENY: &str = "env = { SPIRA_TEST_DENY_LIST = \"declared\" }\n";
    const ONE_DENIED: &str = "disabled\ttest:t0aaaaa\tsp-1\t-\n";

    #[test_id(tpwja6m)]
    #[test]
    fn a_foreign_tier_gets_the_handed_deny_list_as_a_file_and_only_when_one_is_handed() {
        use system_paths::guest::FOREIGN_DENY_LIST;
        let handed = |r: &ForeignRun| {
            r.calls[0]
                .env
                .iter()
                .filter(|(k, _)| k == "SPIRA_TEST_DENY_LIST")
                .map(|(_, v)| v.clone())
                .collect::<Vec<_>>()
        };
        let with = foreign_run("testenv-tier-deny", DECLARED_DENY, Some(ONE_DENIED));
        assert!(
            with.calls[0]
                .mounts
                .contains(&(with.deny_file.clone(), FOREIGN_DENY_LIST.to_string())),
            "{:?}\n{}",
            with.calls[0].mounts,
            with.seen
        );
        assert_eq!(handed(&with), [FOREIGN_DENY_LIST], "{}", with.seen);
        let without = foreign_run("testenv-tier-no-deny", DECLARED_DENY, None);
        assert!(
            without.calls[0]
                .mounts
                .iter()
                .all(|(_, at)| at != FOREIGN_DENY_LIST),
            "{:?}\n{}",
            without.calls[0].mounts,
            without.seen
        );
        assert_eq!(handed(&without), ["declared"], "{}", without.seen);
    }

    #[test_id(tipe6b4)]
    #[test]
    fn a_foreign_tier_is_told_of_the_shared_cache_only_when_one_is_configured() {
        let told = |name: &str, addr: &str, tier_extra: &str| {
            let more = [("SPIRA_SCCACHE_DAV_ADDR", addr)];
            let run = foreign_run_env(name, tier_extra, None, &more);
            run.calls[0]
                .env
                .iter()
                .filter(|(k, _)| k == "SHARED_SCCACHE_ENDPOINT")
                .map(|(_, v)| v.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            told("testenv-tier-cache", "auto:9431", ""),
            ["http://host.containers.internal:9431"]
        );
        assert!(told("testenv-tier-no-cache", "", "").is_empty());
        assert_eq!(
            told(
                "testenv-tier-own-cache",
                "auto:9431",
                "env = { SHARED_SCCACHE_ENDPOINT = \"own\" }\n"
            ),
            ["own"]
        );
    }

    #[test_id(tl69ngi)]
    #[test]
    fn a_foreign_tier_takes_the_jobs_handed_to_a_gate_trial_and_refuses_without_any() {
        let gate = [("CARGO_BUILD_JOBS", ""), ("GATE_STEP_JOBS", "3")];
        let run = foreign_run_env("testenv-tier-gate-jobs", "", None, &gate);
        assert!(
            run.calls[0]
                .env
                .contains(&("CARGO_BUILD_JOBS".into(), "3".into())),
            "{:?}\n{}",
            run.calls[0].env,
            run.seen
        );
        let none = [("CARGO_BUILD_JOBS", "")];
        let run = foreign_run_env("testenv-tier-no-jobs", "", None, &none);
        assert!(run.calls.is_empty(), "{}", run.seen);
        assert!(run.seen.contains("reason=no-jobs"), "{}", run.seen);
    }

    #[test_id(tjn4k7w)]
    #[test]
    fn every_foreign_tier_is_told_all_the_jobs_and_given_no_processor_limit() {
        let six = [("CARGO_BUILD_JOBS", "6")];
        let run = foreign_run_full(
            "testenv-tier-undivided-jobs",
            "[tier.other]\nargv = [\"x\"]\n",
            None,
            &six,
            &crate::fixture::fake::NO_HOST,
            &|_| Ok(None),
            &["--suites", "gate,other"],
        );
        assert_eq!(run.calls.len(), 2, "{}", run.seen);
        for call in &run.calls {
            assert_eq!(call.cpus, None, "{}", call.name);
            for k in [
                "CARGO_BUILD_JOBS",
                "RUST_TEST_THREADS",
                "NEXTEST_TEST_THREADS",
            ] {
                assert!(
                    call.env.contains(&(k.into(), "6".into())),
                    "{k} in {}",
                    call.name
                );
            }
        }
    }

    #[test_id(t9lo8sh)]
    #[test]
    fn a_foreign_run_handed_a_malformed_deny_list_faults_before_any_container() {
        let run = foreign_run("testenv-tier-bad-deny", "", Some("disabled\tsuite:x\n"));
        let last = run.seen.lines().last().unwrap_or_default();
        assert!(
            last.starts_with("VERDICT FAULT") && last.contains("reason=deny-list"),
            "{}",
            run.seen
        );
        assert!(
            run.calls.is_empty(),
            "{} containers started",
            run.calls.len()
        );
    }

    #[test_id(tpth8tu)]
    #[test]
    fn a_foreign_verdict_is_filed_under_the_deny_list_it_was_reached_under() {
        let key = |name: &str, deny: Option<&str>| {
            foreign_run(name, "", deny)
                .results()
                .file_name()
                .unwrap()
                .to_owned()
        };
        let none = key("testenv-key-none", None);
        assert_eq!(
            key("testenv-key-none-again", None),
            none,
            "positive control: the same tree and tiers share a key"
        );
        let one = key("testenv-key-one", Some(ONE_DENIED));
        let other = key(
            "testenv-key-other",
            Some("disabled\ttest:t0bbbbb\tsp-1\t-\n"),
        );
        assert!(
            one != none && other != none && one != other,
            "{none:?} {one:?} {other:?}"
        );
    }

    #[test_id(txd1ajj)]
    #[test]
    fn a_foreign_run_that_never_gets_the_warm_cache_faults_cache_wait_and_names_the_holder() {
        let root = testkit::TempDir::new("testenv-cache-wait");
        let (repo, harness, owner) = (root.join("repo"), root.join("harness"), root.join("owner"));
        for d in [&repo.join(".spira"), &harness.join("spira"), &owner] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            repo.join(".spira/testenv.toml"),
            "image = \"i\"\ncap = 0\n[tier.gate]\nargv = [\"x\"]\n",
        )
        .unwrap();
        fs::write(repo.join("f"), "1").unwrap();
        git(&repo, "git init -q -b main && git add . && git commit -qm base && git checkout -qb topic && echo 2 > f && git add . && git commit -qm topic && git checkout -q main");
        let env: HashMap<String, String> = [
            ("SPIRA_RUN", root.join("run").display().to_string()),
            ("SPIRA_TESTENV_WARM_SLOTS", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0".into()),
            ("SPIRA_TESTENV_MAX_RUNS", "99".into()),
            ("TESTENV_SUITES_AT_ONCE", "2".into()),
            ("CARGO_BUILD_JOBS", "4".into()),
            ("SPIRA_TEST_PAR", "4".into()),
            ("HOME", root.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let lines = std::sync::Mutex::new(vec![]);
        let envf = |k: &str| env.get(k).cloned();
        let out = |l: &str| lines.lock().unwrap().push(l.to_string());
        let sleep = |_: Duration| {};
        let rt = FakeRuntime::new();
        let exe = root.join("runner-exe");
        fs::write(&exe, b"runner").unwrap();
        let deps = Deps {
            rt: &rt,
            tier_host: &crate::fixture::fake::NO_HOST,
            builder: &NoBuild,
            harness: Harness {
                root: harness.clone(),
            },
            env: &envf,
            config: None,
            repo_root: &|_| None,
            policy: &|_| Ok(None),
            settings: test_settings(&env),
            stdin: &String::new,
            out: &out,
            owner_dir: owner.clone(),
            cwd: root.to_path_buf(),
            runner_identity: b"runner-v1".to_vec(),
            warm_refill: &|_, _, _| {},
            spawn_sweep: &|_| {},
            runner_exe: exe,
            sleep: &sleep,
        };
        let cache = spira_config::foreign_cache::dir(
            &spira_config::foreign_cache::root(&root.join("run")),
            "repo",
        );
        spira_config::foreign_cache::prepare(&cache).unwrap();
        let _round =
            spira_config::foreign_cache::Exclusive::try_take(&cache, "round-vm x").unwrap();
        let argv: Vec<String> = ["--suites", "gate", "topic"]
            .iter()
            .map(|s| s.to_string())
            .chain([repo.display().to_string()])
            .collect();
        execute(parse(&argv).unwrap(), &deps);
        let seen = lines.lock().unwrap().join("\n");
        assert!(
            seen.contains("the warm cache stayed held for the 0s cap by round-vm x"),
            "{seen}"
        );
        assert!(seen.contains("reason=cache-wait"), "{seen}");
        assert!(rt.once_calls.lock().unwrap().is_empty());
    }

    #[test_id(tgiyllr)]
    #[test]
    fn a_suite_the_deny_list_disables_is_preempted_and_the_others_still_run() {
        let list = "disabled\tsuite:test-a.sh\tsp-1\t-\nquarantined\ttest:t0xxxxx\tsp-2\t-\n";
        let (last, _, slept, lines) =
            run_with_deny("test", "test-a.sh,test-b.sh", Some(list), None);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("test-a.sh") && l.to_lowercase().contains("disabled")),
            "{lines:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("test-b.sh") && l.to_lowercase().contains("disabled")),
            "{lines:?}"
        );
        assert_eq!(slept, 1, "test-b.sh went on to the pool wait; last={last}");
    }

    fn quarantine_case_preempts(deny: &str, state: Option<&str>) -> (bool, usize, Vec<String>) {
        let (_, _, slept, lines) = run_with_deny("test", "test-a.sh", Some(deny), state);
        let preempted = lines
            .iter()
            .any(|l| l.contains("test-a.sh") && l.to_lowercase().contains("disabled"));
        (preempted, slept, lines)
    }

    const QUARANTINED_A: &str = "quarantined\tsuite:test-a.sh\tsp-1\t-\n";
    const DISABLING_STATE_ROW: &str = "test-a.sh | disabled | 2020-01-01T00:00:00Z | sp-9 | x\n";

    #[test_id(tc6msgp)]
    #[test]
    fn a_quarantined_deny_row_runs_the_suite() {
        let (preempted, slept, lines) = quarantine_case_preempts(QUARANTINED_A, None);
        assert!(!preempted && slept == 1, "quarantined runs: {lines:?}");
    }

    #[test_id(t85pt2y)]
    #[test]
    fn a_tree_suite_state_row_decides_nothing() {
        let (preempted, slept, lines) = quarantine_case_preempts("", Some(DISABLING_STATE_ROW));
        assert!(
            !preempted && slept == 1,
            "a suite-state row in the tree decides nothing: {lines:?}"
        );
    }

    #[test_id(tevzu5o)]
    #[test]
    fn a_tree_suite_state_row_does_not_widen_a_quarantined_deny_row() {
        let (preempted, slept, lines) =
            quarantine_case_preempts(QUARANTINED_A, Some(DISABLING_STATE_ROW));
        assert!(
            !preempted && slept == 1,
            "nor does it widen a quarantined deny row: {lines:?}"
        );
    }

    #[test_id(t7vflws)]
    #[test]
    fn disabled_and_quarantined_rows_together_disable_the_suite() {
        let deny = format!("{QUARANTINED_A}disabled\tsuite:test-a.sh\tsp-2\t-\n");
        let (preempted, _, lines) = quarantine_case_preempts(&deny, None);
        assert!(
            preempted,
            "disabled and quarantined together disable: {lines:?}"
        );
    }

    #[test_id(tf00fqv)]
    #[test]
    fn tests_without_suites_select_the_unit_tier_alone() {
        let (last, _, _, lines) =
            run_flags("test", "unit-tests.sh", None, None, &["--tests", "foo"], "");
        assert!(!last.contains("tests-without-unit-tier"), "{last}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("the unit-tests tier alone")),
            "{lines:?}"
        );
    }

    #[test_id(tpgowvg)]
    #[test]
    fn an_explicit_suite_list_without_the_unit_tier_is_refused_naming_both_exits() {
        let (last, _, _, _) = run_flags(
            "test",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh", "--tests", "foo"],
            "",
        );
        assert!(last.contains("reason=tests-without-unit-tier"), "{last}");
        let m = crate::run::TESTS_WITHOUT_UNIT_TIER;
        assert!(
            m.contains("add unit-tests to --suites") && m.contains("drop --suites"),
            "{m}"
        );
    }

    #[test_id(t81n0yb)]
    #[test]
    fn tests_on_a_diff_touching_no_crate_run_the_crates_that_hold_them() {
        let (last, _, _, lines) = run_flags(
            "test",
            "unit-tests.sh",
            None,
            None,
            &["--tests", "held_test_name"],
            "held_test_name",
        );
        assert!(!last.contains("tests-no-crates"), "{last}");
        assert!(lines.iter().any(|l| l.contains("the diff touches no crate; 1 workspace crate(s) hold them: c")), "{lines:?}");
    }

    #[test_id(tlao49l)]
    #[test]
    fn a_malformed_deny_list_faults_the_run_before_any_suite() {
        let (last, _, slept, _) = run_with_deny(
            "test",
            "test-a.sh",
            Some("disabled\tsuite:test-a.sh\n"),
            None,
        );
        assert!(
            last.starts_with("VERDICT FAULT") && last.contains("reason=deny-list"),
            "{last}"
        );
        assert_eq!(slept, 0);
    }

    #[test_id(tpjgxum)]
    #[test]
    fn a_unit_pool_wait_ends_interrupted_on_a_caught_signal_and_leaves_no_waiter_file() {
        let (last, left, slept) = run_cancelled_while_waiting("unit", "unit-tests.sh");
        assert!(
            last.starts_with("VERDICT FAULT") && last.contains("reason=interrupted"),
            "{last}"
        );
        assert_eq!(left, ["slot.1"], "only the holder's file remains: {left:?}");
        assert_eq!(
            slept, 1,
            "the wait loop, not an earlier check, ended the run"
        );
    }

    #[test_id(tibk7ci)]
    #[test]
    fn a_test_pool_wait_ends_interrupted_on_a_caught_signal_and_leaves_no_waiter_file() {
        let (last, left, slept) = run_cancelled_while_waiting("test", "test-a.sh");
        assert!(
            last.starts_with("VERDICT FAULT") && last.contains("reason=interrupted"),
            "{last}"
        );
        assert_eq!(left, ["slot.1"], "only the holder's file remains: {left:?}");
        assert_eq!(
            slept, 1,
            "the wait loop, not an earlier check, ended the run"
        );
    }

    /// Runs `--suites test-a.sh topic` twice against one repo: once to learn the key, then with
    /// a fresh green verdict for that key seeded and `record` (if any) as test-a.sh's result.
    fn replay_cached_green(record: Option<&str>) -> (Vec<String>, usize) {
        let root = testkit::TempDir::new("testenv-cached-replay");
        let (repo, harness, owner) = (root.join("repo"), root.join("harness"), root.join("owner"));
        for d in [&repo.join("spira"), &harness.join("spira"), &owner] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(
            repo.join("spira/test-a.sh"),
            "#!/usr/bin/env bash\nset -uo pipefail\necho ok\n",
        )
        .unwrap();
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git(&repo, "git init -q -b main && git add . && git commit -qm base && git checkout -qb topic && echo x > x && git add . && git commit -qm topic && git checkout -q main");
        let env: HashMap<String, String> = [
            ("SPIRA_RUN", root.join("run").display().to_string()),
            ("SPIRA_BATCH_LIVENESS_SLEEP", "0".into()),
            ("TESTENV_SUITES_AT_ONCE", "2".into()),
            ("CARGO_BUILD_JOBS", "4".into()),
            ("SPIRA_TEST_PAR", "4".into()),
            ("SPIRA_TESTENV_WARM_SLOTS", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0".into()),
            ("SPIRA_TESTENV_MAX_RUNS", "99".into()),
            ("SPIRA_TEST_PAR", "1".into()),
            ("HOME", root.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let exe = root.join("runner-exe");
        fs::write(&exe, b"runner").unwrap();
        let lines = std::sync::Mutex::new(vec![]);
        let envf = |k: &str| env.get(k).cloned();
        let out = |l: &str| lines.lock().unwrap().push(l.to_string());
        let rt = FakeRuntime::new();
        let full: Vec<String> = ["--suites", "test-a.sh", "topic"]
            .iter()
            .map(|s| s.to_string())
            .chain([repo.display().to_string()])
            .collect();
        let go = || {
            let deps = Deps {
                rt: &rt,
                tier_host: &crate::fixture::fake::NO_HOST,
                builder: &NoBuild,
                harness: Harness {
                    root: harness.clone(),
                },
                env: &envf,
                config: None,
                repo_root: &|_| None,
                policy: &|_| Ok(None),
                settings: test_settings(&env),
                stdin: &String::new,
                out: &out,
                owner_dir: owner.clone(),
                cwd: root.to_path_buf(),
                runner_identity: b"runner-v1".to_vec(),
                warm_refill: &|_, _, _| {},
                spawn_sweep: &|_| {},
                runner_exe: exe.clone(),
                sleep: &|_| {},
            };
            execute(parse(&full).unwrap(), &deps);
        };
        go();
        let results_root = root.join("run/batch-results");
        let key = fs::read_dir(&results_root)
            .unwrap()
            .flatten()
            .next()
            .expect("the first run made a results dir")
            .file_name()
            .to_string_lossy()
            .into_owned();
        let dir = results_root.join(&key);
        for f in fs::read_dir(&dir).unwrap().flatten() {
            let _ = fs::remove_file(f.path());
        }
        if let Some(r) = record {
            fs::write(dir.join("test-a.sh.result"), format!("{r}\n")).unwrap();
        }
        fs::create_dir_all(root.join("run/verdicts")).unwrap();
        fs::write(
            root.join(format!("run/verdicts/batch-{key}")),
            format!(
                "verdict=green\nwhen=2026-11-16T07:33:31Z\nby=testenv-batch\nat={}\n",
                now_epoch()
            ),
        )
        .unwrap();
        lines.lock().unwrap().clear();
        let work_done = || {
            rt.testenv_calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.first().map(String::as_str) != Some("tag"))
                .count()
                + rt.execs.lock().unwrap().len()
        };
        let before = work_done();
        go();
        let after = work_done();
        let got = lines.lock().unwrap().clone();
        (got, after - before)
    }

    fn first_run_lines(
        suite_src: &str,
        tree_files: &[(&str, &str)],
        deny: Option<&str>,
        on_runtime: &dyn Fn(&FakeRuntime),
    ) -> Vec<String> {
        let root = testkit::TempDir::new("testenv-skip-red");
        let (repo, harness, owner) = (root.join("repo"), root.join("harness"), root.join("owner"));
        for d in [&repo.join("spira"), &harness.join("spira"), &owner] {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(repo.join("spira/test-a.sh"), suite_src).unwrap();
        for (name, text) in tree_files {
            fs::write(repo.join(name), text).unwrap();
        }
        fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        git(&repo, "git init -q -b main && git add . && git commit -qm base && git checkout -qb topic && echo x > x && git add . && git commit -qm topic && git checkout -q main");
        let deny_file = root.join("deny-list");
        let mut extra = vec![];
        if let Some(text) = deny {
            fs::write(&deny_file, text).unwrap();
            extra.push(("SPIRA_TEST_DENY_LIST", deny_file.display().to_string()));
        }
        let env: HashMap<String, String> = [
            ("SPIRA_RUN", root.join("run").display().to_string()),
            ("SPIRA_BATCH_LIVENESS_SLEEP", "0".into()),
            ("TESTENV_SUITES_AT_ONCE", "2".into()),
            ("CARGO_BUILD_JOBS", "4".into()),
            ("SPIRA_TEST_PAR", "4".into()),
            ("SPIRA_TESTENV_WARM_SLOTS", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_FREE_MIB", "0".into()),
            ("SPIRA_TESTENV_SCRATCH_MIN_MEM_MIB", "0".into()),
            ("SPIRA_TESTENV_MAX_RUNS", "99".into()),
            ("SPIRA_TEST_PAR", "1".into()),
            ("HOME", root.display().to_string()),
        ]
        .into_iter()
        .chain(extra)
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        let exe = root.join("runner-exe");
        fs::write(&exe, b"runner").unwrap();
        let lines = std::sync::Mutex::new(vec![]);
        let envf = |k: &str| env.get(k).cloned();
        let out = |l: &str| lines.lock().unwrap().push(l.to_string());
        let rt = FakeRuntime::new();
        on_runtime(&rt);
        let full: Vec<String> = ["--suites", "test-a.sh", "topic"]
            .iter()
            .map(|s| s.to_string())
            .chain([repo.display().to_string()])
            .collect();
        let deps = Deps {
            rt: &rt,
            tier_host: &crate::fixture::fake::NO_HOST,
            builder: &NoBuild,
            harness: Harness {
                root: harness.clone(),
            },
            env: &envf,
            config: None,
            repo_root: &|_| None,
            policy: &|_| Ok(None),
            settings: test_settings(&env),
            stdin: &String::new,
            out: &out,
            owner_dir: owner.clone(),
            cwd: root.to_path_buf(),
            runner_identity: b"runner-v1".to_vec(),
            warm_refill: &|_, _, _| {},
            spawn_sweep: &|_| {},
            runner_exe: exe.clone(),
            sleep: &|_| {},
        };
        execute(parse(&full).unwrap(), &deps);
        let got = lines.lock().unwrap().clone();
        got
    }

    const ALLOWLIST: [(&str, &str); 1] = [(
        "spira/skip-allowlist.tsv",
        "test-a.sh\tskip:nothing_to_test\tdeclared\ntest-a.sh\trequires:dolt\tdeclared\n",
    )];

    fn exits_77(rt: &FakeRuntime) {
        rt.suite("test-a.sh", 77, "1..0 # SKIP nothing to test\n");
    }

    #[test_id(tur16lg)]
    #[test]
    fn a_suite_exiting_77_is_red_naming_its_requirement_whatever_the_tree_carries() {
        let lines = first_run_lines(
            "#!/usr/bin/env bash\nexit 77\n",
            &ALLOWLIST,
            None,
            &exits_77,
        );
        assert!(
            lines.iter().any(|l| l.contains("test-a.sh")
                && l.contains("RED")
                && l.contains("undeclared skip — skip:nothing_to_test")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("VERDICT RED")),
            "{lines:#?}"
        );
    }

    #[test_id(tewuznu)]
    #[test]
    fn a_suite_with_an_unmet_requirement_is_red_naming_it_whatever_the_tree_carries() {
        let unmet = |rt: &FakeRuntime| {
            rt.on(
                |r| r.argv.last().map(String::as_str) == Some("dolt"),
                |_| crate::runtime::ExecOutcome {
                    rc: 1,
                    output: String::new(),
                },
            );
        };
        let lines = first_run_lines(
            "#!/usr/bin/env bash\n# requires: dolt\nexit 0\n",
            &ALLOWLIST,
            None,
            &unmet,
        );
        assert!(
            lines.iter().any(|l| l.contains("test-a.sh")
                && l.contains("RED")
                && l.contains("undeclared skip — requires:dolt")),
            "{lines:#?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("VERDICT RED")),
            "{lines:#?}"
        );
    }

    #[test_id(tow8d2y)]
    #[test]
    fn a_quarantined_suite_exiting_77_is_quarantined_red_not_a_skip() {
        let deny = "quarantined\tsuite:test-a.sh\tsp-1\t-\n";
        let lines = first_run_lines(
            "#!/usr/bin/env bash\nexit 77\n",
            &ALLOWLIST,
            Some(deny),
            &exits_77,
        );
        assert!(
            lines.iter().any(|l| l.contains("test-a.sh")
                && l.contains("QUARANTINED-RED")
                && l.contains("undeclared skip — skip:nothing_to_test")),
            "{lines:#?}"
        );
    }

    #[test_id(t1srnmv)]
    #[test]
    fn a_cached_green_replays_each_suites_recorded_line_before_the_verdict() {
        let (lines, calls) = replay_cached_green(Some("ok 100 334 - batch testenv 0"));
        assert_eq!(calls, 0, "a hit must not reach the runtime: {lines:#?}");
        let at = lines
            .iter()
            .position(|l| {
                l.trim_start().starts_with("test-a.sh") && l.contains("ok") && l.contains("334s")
            })
            .unwrap_or_else(|| panic!("no replayed suite line: {lines:#?}"));
        let verdict = lines
            .iter()
            .position(|l| l.starts_with("VERDICT GREEN ran=0 cached="))
            .unwrap_or_else(|| panic!("not served from cache: {lines:#?}"));
        assert!(at < verdict, "{lines:#?}");
    }

    #[test_id(t5vfici)]
    #[test]
    fn a_cached_green_replays_a_skipped_suite_as_skipped() {
        let (lines, calls) = replay_cached_green(Some("skip 100 0 - batch testenv 0"));
        assert_eq!(calls, 0, "a hit must not reach the runtime: {lines:#?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("test-a.sh") && l.contains("SKIPPED")),
            "{lines:#?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("test-a.sh") && l.contains(" ok ")),
            "{lines:#?}"
        );
    }

    #[test_id(tjkmyhx)]
    #[test]
    fn a_cached_green_with_no_suite_record_is_a_miss_and_runs() {
        let (lines, calls) = replay_cached_green(None);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("has no record for test-a.sh — running")),
            "{lines:#?}"
        );
        assert!(!lines.iter().any(|l| l.contains("cached=")), "{lines:#?}");
        assert!(
            calls > 0,
            "the run did not proceed to the runtime: {lines:#?}"
        );
    }

    #[test_id(t0bvzl5)]
    #[test]
    fn one_missing_record_makes_the_whole_cached_replay_a_miss() {
        let dir = testkit::TempDir::new("testenv-cached-lines");
        fs::write(dir.join("test-a.sh.result"), "ok 100 5 - batch testenv 0\n").unwrap();
        let both = ["test-a.sh".to_string(), "test-b.sh".to_string()];
        assert_eq!(
            cached_suite_lines(&dir, &both),
            Err("test-b.sh".to_string())
        );
        fs::write(
            dir.join("test-b.sh.result"),
            "skip 100 0 - batch testenv 0\n",
        )
        .unwrap();
        let lines = cached_suite_lines(&dir, &both).unwrap();
        assert!(
            lines[0].contains("test-a.sh") && lines[0].contains("ok"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("test-b.sh") && lines[1].contains("SKIPPED"),
            "{lines:?}"
        );
    }
}

#[test_id(t6ij5vg)]
#[test]
fn a_sandbox_run_stopped_from_outside_names_its_sender_in_the_red_verdict_and_a_plain_red_does_not()
{
    let stopped = crate::sandbox::Stopped {
        sig: 15,
        by_pid: Some(4242),
        cmd: "kill -TERM 9".into(),
        cgroup: "/user.slice/user-1000.slice/user@1000.service/app.slice/x.service".into(),
    }; // not a path: a cgroup name
    let ran = crate::sandbox::Ran {
        rc: Some(143),
        secs: 424,
        timed_out: false,
        stopped: Some(stopped),
    };
    assert_eq!(
        sandbox_red("unit-tests.sh", &ran).verdict_line(),
        "VERDICT RED ran=1 red=1 first=unit-tests.sh: exit 143 stopped=outside sig=15 by=4242:kill cgroup=x.service"
    );
    assert_eq!(
        sandbox_metrics(&ran, 320),
        "sandbox-metrics runner=sandbox secs=424 compiled=320 rc=143 timed_out=false stopped=outside sig=15 by=4242:kill"
    );
    let plain = crate::sandbox::Ran {
        stopped: None,
        ..ran
    };
    assert_eq!(
        sandbox_metrics(&plain, 320),
        "sandbox-metrics runner=sandbox secs=424 compiled=320 rc=143 timed_out=false"
    );
    assert_eq!(
        sandbox_red("unit-tests.sh", &plain).verdict_line(),
        "VERDICT RED ran=1 red=1 first=unit-tests.sh: exit 143"
    );
}

/// A unit run whose stub script compiles for `compile`, writes the built marker if testenv left
/// one, then tests for `tests`. Either step ends early when this run's cap trips. The run's
/// output, the unit result record it left, and the per-suite timeout the script was run under.
fn timed_unit_run(
    keys: &[(&str, &str)],
    compile: Duration,
    tests: Duration,
) -> (Vec<String>, Option<String>, Option<Option<Duration>>) {
    timed_unit_run_flags(&[], keys, compile, tests)
}

fn timed_unit_run_flags(
    more_flags: &[&str],
    keys: &[(&str, &str)],
    compile: Duration,
    tests: Duration,
) -> (Vec<String>, Option<String>, Option<Option<Duration>>) {
    use crate::fixture::fake::FakeRuntime;
    let at = std::sync::Arc::new(std::sync::Mutex::new(PathBuf::new()));
    let timeout = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, timed) = (at.clone(), timeout.clone());
    let setup = move |rt: &FakeRuntime, root: &Path| {
        *seen.lock().unwrap() = root.to_path_buf();
        let (root, timed) = (root.to_path_buf(), timed.clone());
        rt.on(
            |r| {
                r.argv
                    .get(1)
                    .is_some_and(|a| a.ends_with("spira/unit-tests.sh"))
            },
            move |req| {
                *timed.lock().unwrap() = Some(req.timeout);
                // Serial mode: the script runs on the thread the run's cap is armed on.
                crate::cap::OBSERVE_CAP.with(|o| o.set(true));
                // clock-safe: the exec deadline the run under test set; the stub plays run_bounded, which reads the real clock
                let past_deadline = || req.live_deadline().is_some_and(|d| Instant::now() >= d);
                let cut_within = |step: Duration| {
                    let began = Instant::now();
                    while began.elapsed() < step && !crate::cap::tripped() && !past_deadline() {
                        // clock-safe: the stub step's length, cut short by the cap's trip signal or the exec's deadline; neither has an injectable clock
                        std::thread::yield_now();
                    }
                    crate::cap::tripped() || past_deadline()
                };
                let killed = || crate::runtime::ExecOutcome {
                    rc: if past_deadline() {
                        crate::runtime::RC_DEADLINE
                    } else {
                        crate::runtime::RC_CANCELLED
                    },
                    ..Default::default()
                };
                if compile == Duration::MAX {
                    let cap = crate::cap::handle();
                    cap.advance(crate::cap::left().unwrap_or_default() + Duration::from_secs(1));
                    if crate::cap::left() == Some(Duration::ZERO) {
                        return killed();
                    }
                } else if cut_within(compile) {
                    return killed();
                }
                if let Some(marker) = admission_wait::find_file(&root, "target/unit-tests.built") {
                    fs::write(marker, "built\n").unwrap();
                }
                if cut_within(tests) {
                    return killed();
                }
                Default::default()
            },
        );
    };
    let record = std::cell::RefCell::new(None);
    let after = || *record.borrow_mut() = unit_result(&at.lock().unwrap());
    let flags: Vec<&str> = more_flags
        .iter()
        .copied()
        .chain(["--mode", "serial", "--suites", "unit-tests.sh"])
        .collect();
    let (.., lines) = admission_wait::run_flags_rt(
        "none",
        "unit-tests.sh",
        None,
        None,
        &flags,
        "",
        keys,
        &setup,
        &after,
    );
    crate::cap::OBSERVE_CAP.with(|o| o.set(false));
    let timeout = *timeout.lock().unwrap();
    (lines, record.into_inner(), timeout)
}

fn unit_result(root: &Path) -> Option<String> {
    admission_wait::find_file(&root.join("run/batch-results"), "unit-tests.sh.result")
        .map(|p| fs::read_to_string(p).unwrap())
}

/// Runs `run` against a fresh collector until its record is delivered. A record the product
/// dropped at its delivery bound (counted in `push_failed`) is a loaded host, so that attempt is
/// repeated; a record missing without a counted loss fails the test.
fn delivered_events<T>(
    run: impl Fn(&spira_otel::fixture::Collector) -> T,
) -> (T, Vec<spira_otel::fixture::Event>) {
    for _ in 0..5 {
        let collector = spira_otel::fixture::Collector::start();
        let lost = spira_otel::logs::push_failed();
        let out = run(&collector);
        let arrived = collector.wait_until(|posts| !posts.is_empty(), Duration::from_secs(10));
        if arrived || spira_otel::logs::push_failed() == lost {
            assert!(arrived, "record neither delivered nor counted lost");
            return (out, collector.events());
        }
    }
    panic!("the record was dropped at its delivery bound on every attempt");
}

#[test_id(t2axxuc)]
#[test]
fn every_run_sends_one_verdict_record_naming_its_bead_suites_and_seconds() {
    use spira_otel::logs::Attr;
    let text = |v: &str| Some(Attr::Str(v.into()));

    let (lines, got) = delivered_events(|collector| {
        let cut = [
            ("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr()),
            ("SPIRA_TESTENV_SUITE_CAP", "0"),
            ("SPIRA_WORK_BEAD_ID", "sp-fixture"),
        ];
        timed_unit_run(&cut, Duration::ZERO, Duration::from_secs(20)).0
    });
    assert!(
        lines.last().unwrap().contains(" reason=over-cap "),
        "{lines:?}"
    );
    assert_eq!(got.len(), 1, "{got:?}");
    let fault = &got[0];
    assert_eq!(
        (fault.service.as_str(), fault.body.as_str()),
        ("spira-testenv", "testenv.verdict")
    );
    for (key, want) in [
        ("verdict", "FAULT"),
        ("reason", "over-cap"),
        ("bead", "sp-fixture"),
        ("repo", "repo"),
        ("branch", "topic"),
    ] {
        assert_eq!(fault.attr(key).cloned(), text(want), "{key}: {fault:?}");
    }
    assert_eq!(fault.attr("rc"), Some(&Attr::Int(2)), "{fault:?}");
    assert_eq!(
        fault.attr("suites"),
        Some(&Attr::Strs(vec!["unit-tests.sh".into()])),
        "{fault:?}"
    );
    for key in ["suite_s", "slot_wait_s", "ran", "red", "skipped"] {
        assert!(
            matches!(fault.attr(key), Some(Attr::Int(_))),
            "{key}: {fault:?}"
        );
    }
    assert_eq!(
        (fault.attr("session"), fault.attr("tests")),
        (None, None),
        "{fault:?}"
    );

    let setup = |rt: &crate::fixture::fake::FakeRuntime, _: &Path| {
        rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n")
    };
    let (last, got) = delivered_events(|collector| {
        admission_wait::run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &[("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr())],
            &setup,
            &|| {},
        )
        .0
    });
    assert!(last.starts_with("VERDICT GREEN ran=1"), "{last}");
    assert_eq!(got.len(), 1, "one record a run: {got:?}");
    let green = &got[0];
    for (key, want) in [("verdict", "GREEN"), ("reason", "-"), ("bead", "")] {
        assert_eq!(green.attr(key).cloned(), text(want), "{key}: {green:?}");
    }
    assert_eq!(green.attr("ran"), Some(&Attr::Int(1)), "{green:?}");
}

#[test_id(turx5ec)]
#[test]
fn a_collector_that_is_unset_or_never_answers_changes_no_verdict_and_cannot_hold_the_run() {
    let silent = spira_otel::fixture::Collector::hanging();
    // The run's stdout without its log lines and seconds, its last line, and the time from its
    // suite starting to the run being over.
    let run = |endpoint: &str| {
        let started = std::sync::Arc::new(std::sync::Mutex::new(None));
        let at_suite = started.clone();
        let setup = move |rt: &crate::fixture::fake::FakeRuntime, _: &Path| {
            let at_suite = at_suite.clone();
            rt.on(
                |r| r.argv.last().is_some_and(|a| a.ends_with("test-a.sh")),
                move |_| {
                    *at_suite.lock().unwrap() = Some(Instant::now()); // clock-safe: the bound under test is wall time on a real socket
                    Default::default()
                },
            );
        };
        let took = std::cell::Cell::new(None);
        let after = || took.set(started.lock().unwrap().map(|t: Instant| t.elapsed()));
        let keys = [("SPIRA_OTEL_COLLECTOR_ENDPOINT", endpoint)];
        let (.., lines) = admission_wait::run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &["--suites", "test-a.sh"],
            "",
            &keys,
            &setup,
            &after,
        );
        let stdout: Vec<String> = lines
            .iter()
            .filter(|l| !l.contains(" spira: batch: "))
            .map(|l| l.replace(|c: char| c.is_ascii_digit(), ""))
            .collect();
        (
            stdout,
            lines.last().unwrap().clone(),
            took.get().expect("the suite ran"),
        )
    };
    let (unset, last, _) = run("");
    let (unanswered, _, took) = run(silent.addr());
    assert!(
        silent.wait_until(|p| !p.is_empty(), Duration::from_secs(30)),
        "positive control: the record is on the wire"
    );
    assert_eq!(unanswered, unset);
    assert!(last.starts_with("VERDICT GREEN ran=1 "), "{last}");
    assert!(
        took < crate::telemetry::VERDICT_BOUND + Duration::from_secs(1),
        "{took:?}"
    );
}

#[test_id(tlqbtt3)]
#[test]
fn a_run_cut_off_by_the_watchdog_sends_its_one_record_with_the_suites_and_seconds() {
    use spira_otel::logs::Attr;
    let collector = std::sync::Arc::new(spira_otel::fixture::Collector::start());
    let (exit, exited) = std::sync::mpsc::channel();
    crate::cap::CUT_OFF_STAND_IN.with(|c| *c.borrow_mut() = Some(exit));
    let exited = std::sync::Arc::new(std::sync::Mutex::new(exited));
    let at_exit = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (seen, held) = (at_exit.clone(), collector.clone());
    let setup = move |rt: &crate::fixture::fake::FakeRuntime, _: &Path| {
        let (exited, seen, held) = (exited.clone(), seen.clone(), held.clone());
        rt.on(
            |r| r.argv.last().is_some_and(|a| a.ends_with("test-a.sh")),
            move |_| {
                // Serial mode: this is the thread the cap is armed on, and it does not unwind
                // until the watchdog has had its last act.
                crate::cap::handle().cut(crate::cap::OVER_CAP, "cut".into());
                exited
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(30))
                    .expect("the watchdog cut the run off");
                *seen.lock().unwrap() = Some(held.events().len());
                Default::default()
            },
        );
    };
    let keys = [
        ("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr()),
        ("SPIRA_WORK_BEAD_ID", "sp-fixture"),
    ];
    let flags = ["--mode", "serial", "--suites", "test-a.sh"];
    let (last, ..) = admission_wait::run_flags_rt(
        "none",
        "test-a.sh",
        None,
        None,
        &flags,
        "",
        &keys,
        &setup,
        &|| {},
    );
    assert!(
        last.contains(" reason=over-cap "),
        "positive control: the run unwound afterwards too: {last}"
    );
    assert_eq!(
        *at_exit.lock().unwrap(),
        Some(1),
        "delivered before the watchdog's exit, while the run was still stuck"
    );
    let got = collector.events();
    assert_eq!(
        got.len(),
        1,
        "the unwound run sends no second record: {got:?}"
    );
    assert_eq!(
        got[0].attr("reason"),
        Some(&Attr::Str("over-cap".into())),
        "{got:?}"
    );
    assert_eq!(
        got[0].attr("bead"),
        Some(&Attr::Str("sp-fixture".into())),
        "{got:?}"
    );
    assert_eq!(
        got[0].attr("suites"),
        Some(&Attr::Strs(vec!["test-a.sh".into()])),
        "{got:?}"
    );
    assert!(
        matches!(got[0].attr("suite_s"), Some(Attr::Int(_))),
        "{got:?}"
    );
}

#[test_id(tx15w0e)]
#[test]
fn a_run_that_panics_still_sends_its_record() {
    use spira_otel::logs::Attr;
    let collector = spira_otel::fixture::Collector::start();
    let setup = |rt: &crate::fixture::fake::FakeRuntime, _: &Path| {
        rt.on(
            |r| r.argv.last().is_some_and(|a| a.ends_with("test-a.sh")),
            |_| panic!("planted"),
        );
    };
    let keys = [("SPIRA_OTEL_COLLECTOR_ENDPOINT", collector.addr())];
    let flags = ["--mode", "serial", "--suites", "test-a.sh"];
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        admission_wait::run_flags_rt(
            "none",
            "test-a.sh",
            None,
            None,
            &flags,
            "",
            &keys,
            &setup,
            &|| {},
        )
    }));
    assert!(ran.is_err(), "the panic still reaches the caller");
    let got = collector.events();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        got[0].attr("reason"),
        Some(&Attr::Str("exit-101".into())),
        "{got:?}"
    );
    assert_eq!(got[0].attr("rc"), Some(&Attr::Int(101)), "{got:?}");
}

/// A unit run in the sandbox runner, with `stub` standing in for bwrap and all it runs: `$tree`
/// is the run's worktree. The run's output and the unit result record it left.
fn sandboxed_unit_run(keys: &[(&str, &str)], stub: &str) -> (Vec<String>, Option<String>) {
    sandboxed_unit_run_flags(&[], keys, stub)
}

fn sandboxed_unit_run_flags(
    more_flags: &[&str],
    keys: &[(&str, &str)],
    stub: &str,
) -> (Vec<String>, Option<String>) {
    sandboxed_unit_run_inspecting(more_flags, keys, stub, &|_| {})
}

/// `inspect` sees the root the run's cargo targets live under, before it is removed.
fn sandboxed_unit_run_inspecting(
    more_flags: &[&str],
    keys: &[(&str, &str)],
    stub: &str,
    inspect: &dyn Fn(&Path),
) -> (Vec<String>, Option<String>) {
    sandboxed_unit_run_seeded(more_flags, keys, stub, &|_, _| {}, inspect)
}

/// `seed` sees the targets root and the fixture root before the run starts.
fn sandboxed_unit_run_seeded(
    more_flags: &[&str],
    keys: &[(&str, &str)],
    stub: &str,
    seed: &dyn Fn(&Path, &Path),
    inspect: &dyn Fn(&Path),
) -> (Vec<String>, Option<String>) {
    let tools = testkit::TempDir::new("testenv-bwrap-stand-in");
    let bwrap = tools.path().join("bwrap");
    testkit::write_exe(
        &bwrap,
        &format!(
            "#!/bin/sh\ncase \"$*\" in *\"-- true\") exit 0 ;; esac\n\
             while [ $# -gt 0 ]; do if [ \"$1\" = --bind ] && [ -f \"$2/spira/unit-tests.sh\" ]; then tree=$2; fi; shift; done\n{stub}\n"
        ),
    );
    BWRAP_STAND_IN.with(|b| *b.borrow_mut() = Some(bwrap.display().to_string()));
    crate::cap::OBSERVE_CAP.with(|o| o.set(true));
    let at = std::sync::Arc::new(std::sync::Mutex::new(PathBuf::new()));
    let seen = at.clone();
    let targets = tools.path().join("targets");
    let setup = |_: &crate::fixture::fake::FakeRuntime, root: &Path| {
        *seen.lock().unwrap() = root.to_path_buf();
        seed(&targets, root);
    };
    let record = std::cell::RefCell::new(None);
    let after = || {
        *record.borrow_mut() = unit_result(&at.lock().unwrap());
        inspect(&tools.path().join("targets"));
    };
    let target = tools.path().join("targets").display().to_string();
    let keys: Vec<(&str, &str)> = keys
        .iter()
        .copied()
        .chain([("SPIRA_TESTENV_SANDBOX_TARGET_ROOT", target.as_str())])
        .collect();
    let flags: Vec<&str> = more_flags
        .iter()
        .copied()
        .chain(["--runner", "sandbox", "--suites", "unit-tests.sh"])
        .collect();
    let (.., lines) = admission_wait::run_flags_rt(
        "none",
        "unit-tests.sh",
        None,
        None,
        &flags,
        "",
        &keys,
        &setup,
        &after,
    );
    crate::cap::OBSERVE_CAP.with(|o| o.set(false));
    BWRAP_STAND_IN.with(|b| *b.borrow_mut() = None);
    (lines, record.into_inner())
}

#[test_id(t5r6vd9)]
#[test]
fn a_sandboxed_run_records_the_tree_it_mounted_on_each_unit_it_compiled() {
    let unit = "debug/.fingerprint/crate-a-0123456789abcdef";
    let stub = format!(
        "for t in \"$(dirname \"$0\")\"/targets/*; do mkdir -p \"$t/{unit}\"; : > \"$t/{unit}/invoked.timestamp\"; echo \"$tree\" > \"$t/../tree\"; done"
    );
    let seen = std::cell::RefCell::new(None);
    sandboxed_unit_run_inspecting(&[], &[], &stub, &|targets| {
        let tree = fs::read_to_string(targets.join("tree")).unwrap();
        let mark = fs::read_dir(targets)
            .unwrap()
            .flatten()
            .find_map(|t| fs::read_to_string(t.path().join(unit).join("compiled-at-mount")).ok());
        let tree = fs::canonicalize(tree.trim()).unwrap();
        *seen.borrow_mut() = Some((mark, tree));
    });
    let (mark, tree) = seen.into_inner().expect("the run was inspected");
    assert_eq!(
        mark.expect("the unit is marked"),
        format!("{}\n{}\n", crate::sandbox::TREE_MOUNT, tree.display())
    );
}

fn assert_build_hang(lines: &[String]) {
    let last = lines.last().unwrap();
    assert!(
        last.starts_with("VERDICT FAULT rc=2 ") && last.contains(" reason=build-hang "),
        "{lines:?}"
    );
    let want = "unit-tests: compile still running at the 1s hang guard (SPIRA_TESTENV_BUILD_HANG_SECS) after ";
    assert!(
        lines
            .iter()
            .any(|l| l.contains(want) && l.ends_with("s — a hang, not a test verdict")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("over-cap")), "{lines:?}");
}

#[test_id(t8vl4hd)]
#[test]
fn a_compile_longer_than_the_suite_cap_does_not_spend_it_and_the_tests_verdict_stands() {
    let (lines, _, timeout) = timed_unit_run(&[], Duration::MAX, Duration::ZERO);
    let last = lines.last().unwrap();
    assert!(last.starts_with("VERDICT GREEN ran=1"), "{lines:?}");
    assert!(
        last.contains(" slot_wait=0s "),
        "a compile is not queueing: {lines:?}"
    );
    assert_eq!(
        timeout,
        Some(None),
        "the per-suite timeout bounds no compile"
    );
}

#[test_id(txa9gwx)]
#[test]
fn a_compile_still_running_at_the_hang_guard_is_a_build_hang_and_no_test_verdict() {
    let keys = [
        ("SPIRA_TESTENV_SUITE_CAP", "600"),
        ("SPIRA_TESTENV_BUILD_HANG_SECS", "1"),
    ];
    let (lines, record, _) = timed_unit_run(&keys, Duration::from_secs(15), Duration::ZERO);
    assert_build_hang(&lines);
    assert!(
        record
            .as_deref()
            .is_none_or(|r| r.starts_with("unreached ")),
        "{record:?}"
    );
}

#[test_id(t15699s)]
#[test]
fn tests_that_outlive_the_suite_cap_after_the_compile_are_still_over_cap() {
    let (lines, ..) = timed_unit_run(
        &[("SPIRA_TESTENV_SUITE_CAP", "5")],
        Duration::ZERO,
        Duration::from_secs(20),
    );
    assert!(
        lines.last().unwrap().contains(" reason=over-cap "),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("was still running at the 5s cap (suite cap)")),
        "{lines:?}"
    );
}

#[test_id(tcxab8j)]
#[test]
fn a_sandbox_run_leaves_the_script_the_nextest_tiers_under_the_configured_deadlines() {
    let kept = testkit::TempDir::new("testenv-sandbox-plan");
    let stub = format!(
        "cp \"$tree/target/unit-tests.run\" \"$tree/target/unit-tests.wrapper\" \"$tree/{}\" {}",
        gate::compose::NEXTEST_CONFIG,
        kept.path().display()
    );
    let keys = [
        ("RUST_TEST_THREADS", "7"),
        ("SPIRA_UNIT_TEST_DEADLINE_SECS", "13"),
        ("SPIRA_INTEGRATION_TEST_DEADLINE_SECS", "17"),
    ];
    let (lines, _) = sandboxed_unit_run(&keys, &stub);
    assert_the_rounds_test_step(kept.path(), &lines);
}

/// `kept` holds what the script found when it started, under [`ROUND_STEP_KEYS`].
fn assert_the_rounds_test_step(kept: &Path, lines: &[String]) {
    let read = |name: &str| {
        fs::read_to_string(kept.join(name)).unwrap_or_else(|e| panic!("{name}: {e}: {lines:?}"))
    };
    let run = read("unit-tests.run");
    assert!(
        run.contains("cargo nextest run ") && run.contains("--test-threads=7 -- \"$@\""),
        "{run}"
    );
    assert!(read("unit-tests.wrapper").contains("stall-capture\n"));
    let config = read("gate-unit-nextest.toml");
    assert!(
        config.contains("period = \"13s\"") && config.contains("period = \"17s\""),
        "{config}"
    );
}

const ROUND_STEP_KEYS: [(&str, &str); 3] = [
    ("RUST_TEST_THREADS", "7"),
    ("SPIRA_UNIT_TEST_DEADLINE_SECS", "13"),
    ("SPIRA_INTEGRATION_TEST_DEADLINE_SECS", "17"),
];

/// A unit run through the container path, `rc` and `output` standing in for the script; `kept`
/// receives the files it found in its tree. `prepare` sees the root that holds `repo`.
#[allow(clippy::too_many_arguments)]
fn container_unit_run(
    suites: &str,
    flags: &[&str],
    keys: &[(&str, &str)],
    deny: Option<&str>,
    shell_only: &str,
    prepare: &dyn Fn(&Path),
    (rc, output): (i32, &str),
    kept: &Path,
) -> Vec<String> {
    let output = output.to_string();
    let answer = move |_: &str| (rc, output.clone());
    container_unit_run_answering(suites, flags, keys, deny, shell_only, prepare, answer, kept)
}

/// [`container_unit_run`] whose unit script answers from the run it was left (`unit-tests.run`).
#[allow(clippy::too_many_arguments)]
fn container_unit_run_answering(
    suites: &str,
    flags: &[&str],
    keys: &[(&str, &str)],
    deny: Option<&str>,
    shell_only: &str,
    prepare: &dyn Fn(&Path),
    answer: impl Fn(&str) -> (i32, String) + Clone + Send + Sync + 'static,
    kept: &Path,
) -> Vec<String> {
    let kept = kept.to_path_buf();
    let setup = move |rt: &crate::fixture::fake::FakeRuntime, root: &Path| {
        prepare(root);
        let calls = kept.join("testenv-calls");
        *rt.on_testenv.lock().unwrap() = Some(Box::new(move |args: &[String]| {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&calls)
                .unwrap();
            writeln!(f, "{}", args.join(" ")).unwrap();
        }));
        rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n");
        let (root, kept, answer) = (root.to_path_buf(), kept.clone(), answer.clone());
        rt.on(
            |r| {
                r.argv
                    .get(1)
                    .is_some_and(|a| a.ends_with("spira/unit-tests.sh"))
            },
            move |_| {
                for rel in [
                    crate::unit::RUN_REL,
                    crate::unit::WRAPPER_REL,
                    crate::unit::DENY_REL,
                    gate::compose::NEXTEST_CONFIG,
                ] {
                    if let Some(f) = admission_wait::find_file(&root, rel) {
                        fs::copy(&f, kept.join(f.file_name().unwrap())).unwrap();
                    }
                }
                let run = fs::read_to_string(kept.join("unit-tests.run")).unwrap_or_default();
                let (rc, output) = answer(&run);
                crate::runtime::ExecOutcome { rc, output }
            },
        );
    };
    let (.., lines) = admission_wait::run_flags_rt(
        "none",
        suites,
        deny,
        None,
        flags,
        shell_only,
        keys,
        &setup,
        &|| {},
    );
    lines
}

const BY_CONTAINER: [&str; 4] = ["--runner", "container", "--suites", "unit-tests.sh"];

#[test_id(t0bsu1y)]
#[test]
fn a_container_run_leaves_the_script_the_nextest_tiers_under_the_configured_deadlines() {
    let kept = testkit::TempDir::new("testenv-container-plan");
    let lines = container_unit_run(
        "unit-tests.sh",
        &BY_CONTAINER,
        &ROUND_STEP_KEYS,
        None,
        "",
        &|_| {},
        (0, ""),
        kept.path(),
    );
    assert_the_rounds_test_step(kept.path(), &lines);
    let up = fixture_start(kept.path());
    assert!(!up.contains("--nested-containers"), "{up}");
    let run = fs::read_to_string(kept.path().join("unit-tests.run")).unwrap();
    assert!(run.starts_with("cargo fetch --locked "), "{run}");
    assert!(
        !run.contains("SPIRA_VM_CONTAINER_TEST") && run.contains(gate::compose::AROUND),
        "{run}"
    );
}

/// The arguments the run started its fixture container with.
fn fixture_start(kept: &Path) -> String {
    fs::read_to_string(kept.join("testenv-calls"))
        .unwrap()
        .lines()
        .find(|l| l.starts_with("up "))
        .unwrap()
        .to_string()
}

#[test_id(tv8kd3r)]
#[test]
fn a_sandboxed_filtered_run_that_left_a_named_marked_test_out_runs_it_in_a_container() {
    let name = "needs_a_backend";
    let stub = format!(
        "echo '        SKIP [         ] (───) a::it m::{name}::needs_nested_containers::t000000'"
    );
    let held = |_: &Path, root: &Path| {
        admission_wait::git(
            &root.join("repo"),
            &format!("git checkout -q topic && echo '// {name}' > c/src/lib.rs && git commit -qam held && git checkout -q main"),
        )
    };
    let (lines, _) = sandboxed_unit_run_seeded(&["--tests", name], &[], &stub, &held, &|_| {});
    assert!(
        lines
            .iter()
            .any(|l| l.contains("runner=container with nested containers for this run")),
        "{lines:#?}"
    );
}

#[test_id(tt1f4yc)]
#[test]
fn a_sandboxed_run_names_a_marked_test_it_left_out_and_does_not_count_it_as_run() {
    let name = "needs_a_backend";
    let stub = format!(
        "echo '        SKIP [         ] (───) a::it m::{name}::needs_nested_containers::t000000'; echo '        PASS [   0.010s] (1/1) a::it m::other::t000001'"
    );
    let (lines, _) = sandboxed_unit_run_seeded(&[], &[], &stub, &|_, _| {}, &|_| {});
    assert!(
        lines
            .iter()
            .any(|l| l.contains("NOT RUN, 1 test(s)") && l.ends_with(name)),
        "{lines:#?}"
    );
    let last = lines.last().unwrap();
    assert!(
        last.starts_with("VERDICT GREEN ran=1") && last.ends_with(&format!(" not_run={name}")),
        "{lines:#?}"
    );
}

#[test_id(t0xerb6)]
#[test]
fn a_fixture_whose_inner_podman_cannot_start_is_a_fault_and_no_red_branch() {
    let kept = testkit::TempDir::new("testenv-container-no-inner");
    let name = "needs_a_backend";
    let lines = container_unit_run(
        "unit-tests.sh",
        &["--tests", name, "--nested-containers", name],
        &[],
        None,
        name,
        &|_| {},
        (crate::unit::NESTED_SETUP_RC, ""),
        kept.path(),
    );
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("VERDICT FAULT rc=2 ran=1 reason=nested-containers"),
        "{lines:#?}"
    );
}

#[test_id(tukjfdl)]
#[test]
fn a_named_test_the_deny_list_leaves_out_does_not_end_the_run_unjudged() {
    let kept = testkit::TempDir::new("testenv-container-denied");
    let output = "        SKIP [         ] (───) a::it m::needs_a_backend::needs_nested_containers::t000000\n     Summary [   0.010s] 0 tests run: 0 passed, 1 skipped\n";
    let lines = container_unit_run(
        "unit-tests.sh",
        &[
            "--tests",
            "needs_a_backend",
            "--nested-containers",
            "needs_a_backend",
        ],
        &[],
        Some("disabled\ttest:t000000\tsp-x\t-\n"),
        "needs_a_backend",
        &|_| {},
        (0, output),
        kept.path(),
    );
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN"),
        "{lines:#?}"
    );
}

#[test_id(tb3c6yo)]
#[test]
fn a_named_test_that_needs_a_running_system_runs_under_nextest_in_the_container() {
    let name = "a_run_pushes_its_invocation_duration_and_outcome";
    let kept = testkit::TempDir::new("testenv-container-named");
    let mut keys = ROUND_STEP_KEYS.to_vec();
    keys.push(("SPIRA_TESTENV_UNIT_RUNNER", "sandbox"));
    let output = format!(
        "        PASS [   0.010s] (1/1) a::it m::{name}\n     Summary [   0.010s] 1 test run: 1 passed, 0 skipped\n"
    );
    let lines = container_unit_run(
        "unit-tests.sh",
        &["--tests", name, "--nested-containers", name],
        &keys,
        None,
        name,
        &|_| {},
        (0, &output),
        kept.path(),
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("runner=container with nested containers for this run")),
        "{lines:#?}"
    );
    let up = fixture_start(kept.path());
    assert!(up.contains("--nested-containers"), "{up}");
    let run = fs::read_to_string(kept.path().join("unit-tests.run")).unwrap();
    assert!(run.contains("--test-threads=1 -- \"$@\""), "{run}");
    assert!(
        run.starts_with("export SPIRA_VM_CONTAINER_TEST=1 ")
            && run.contains("--run-ignored all")
            && run.contains("driver = \"vfs\"")
            && !run.contains(gate::compose::AROUND),
        "{run}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with(&format!("ran 1 test(s): m::{name}"))),
        "{lines:#?}"
    );
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN ran=1 "),
        "{lines:#?}"
    );
}

#[test_id(tjb57e6)]
#[test]
fn a_container_that_could_not_start_nextest_is_a_fault_and_no_red_branch() {
    let kept = testkit::TempDir::new("testenv-container-no-nextest");
    let lines = container_unit_run(
        "unit-tests.sh",
        &BY_CONTAINER,
        &[],
        None,
        "",
        &|_| {},
        (
            gate::compose::NO_NEXTEST_RC,
            "gate: the test sandbox could not start cargo nextest\n",
        ),
        kept.path(),
    );
    let last = lines.last().unwrap();
    assert!(
        last.starts_with("VERDICT FAULT rc=2 ran=0 reason=unit-no-nextest"),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.starts_with("red ")
            || l.contains(" red unit-tests.sh")
            || l.contains("suite(s) red")),
        "{lines:#?}"
    );
}

#[test_id(trs4zve)]
#[test]
fn a_red_container_run_names_the_failing_tests_from_nextests_output() {
    let kept = testkit::TempDir::new("testenv-container-red");
    let output = "        FAIL [   0.020s] (1/1) a m::bad::tbbbbbb\n  stderr ───\n    thread 'm::bad::tbbbbbb' panicked at src/a.rs:9:5:\n    no broker\n     Summary [   0.030s] 1 test run: 0 passed, 1 failed, 0 skipped\n";
    let lines = container_unit_run(
        "unit-tests.sh",
        &BY_CONTAINER,
        &[],
        None,
        "",
        &|_| {},
        (100, output),
        kept.path(),
    );
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with("unit-tests: 1 failing test(s):")),
        "{lines:#?}"
    );
    assert!(
        lines.iter().any(|l| l.ends_with("  m::bad::tbbbbbb")),
        "{lines:#?}"
    );
    assert!(
        lines.last().unwrap().starts_with("VERDICT RED ran=1 red=1"),
        "{lines:#?}"
    );
}

#[test_id(t6i3bvj)]
#[test]
fn a_unit_run_beside_other_suites_still_leaves_out_the_denied_tests() {
    let kept = testkit::TempDir::new("testenv-container-deny");
    let lines = container_unit_run(
        "unit-tests.sh,test-a.sh",
        &["--suites", "unit-tests.sh,test-a.sh"],
        &[],
        Some("disabled\ttest:t0aaaaa\tsp-x\t9999999999\n"),
        "",
        &|_| {},
        (0, ""),
        kept.path(),
    );
    let denied = fs::read_to_string(kept.path().join("unit-tests.deny"));
    assert_eq!(denied.ok().as_deref(), Some("::t0aaaaa\n"), "{lines:#?}");
}

/// `stale-0` is the most recently used of the `n` seeded targets.
fn seed_stale_targets(targets: &Path, n: u64) {
    for i in 0..n {
        let p = targets.join(format!("stale-{i}"));
        fs::create_dir_all(&p).unwrap();
        fs::File::open(&p)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(1000 + i * 100))
            .unwrap();
    }
}

fn target_names(targets: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(targets)
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

const KEEP_TWO: (&str, &str) = ("SPIRA_TESTENV_SANDBOX_TARGET_KEEP", "2");

#[test_id(tiy7iye)]
#[test]
fn a_sandboxed_run_that_faults_after_creating_its_target_still_prunes() {
    let left = std::cell::RefCell::new(Vec::new());
    let (lines, _) = sandboxed_unit_run_seeded(
        &[],
        &[KEEP_TWO],
        "exit 0",
        &|targets, root| {
            seed_stale_targets(targets, 3);
            let info = root.join("repo/.git/objects/info");
            fs::create_dir_all(&info).unwrap();
            let gone = root.join("no-such-store");
            fs::write(info.join("alternates"), format!("{}\n", gone.display())).unwrap();
        },
        &|targets| *left.borrow_mut() = target_names(targets),
    );
    assert!(
        lines.last().unwrap().contains(" reason=sandbox-start "),
        "{lines:?}"
    );
    let left = left.into_inner();
    assert_eq!(left.len(), 2, "{left:?} {lines:?}");
    assert!(left.contains(&"stale-0".to_string()), "{left:?}");
}

#[test_id(t1mfy2i)]
#[test]
fn a_green_sandboxed_run_leaves_its_own_target_and_the_most_recent_other() {
    let left = std::cell::RefCell::new(Vec::new());
    let (lines, _) = sandboxed_unit_run_seeded(
        &[],
        &[KEEP_TWO],
        "echo built > \"$tree/target/unit-tests.built\"",
        &|targets, _| seed_stale_targets(targets, 5),
        &|targets| *left.borrow_mut() = target_names(targets),
    );
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN "),
        "{lines:?}"
    );
    let left = left.into_inner();
    assert_eq!(left.len(), 2, "{left:?} {lines:?}");
    assert!(left[0].starts_with("spira-unit-cargo-target-"), "{left:?}");
    assert_eq!(left[1], "stale-0", "{left:?}");
}

/// Runs `script` with `$t` naming the run's own target and `$note` a file the test reads back.
fn on_own_target(script: &str, inspect: &dyn Fn(&Path, &Path)) {
    let stub = format!(
        "note=\"$(dirname \"$0\")\"/targets/.note\nfor t in \"$(dirname \"$0\")\"/targets/spira-*; do [ -d \"$t\" ] && {{ {script}; }}; done\nexit 0"
    );
    sandboxed_unit_run_inspecting(&[], &[], &stub, &|targets| {
        let own = target_names(targets).pop().unwrap();
        inspect(&targets.join(own), &targets.join(".note"));
    });
}

#[test_id(tgvh18k)]
#[test]
fn a_sandboxed_run_holds_its_target_while_it_runs() {
    let seen = std::cell::RefCell::new(String::new());
    on_own_target(
        "if flock -n -x \"$t\" true; then echo free; else echo held; fi > \"$note\"",
        &|_, note| *seen.borrow_mut() = fs::read_to_string(note).unwrap(),
    );
    assert_eq!(seen.into_inner(), "held\n");
}

#[test_id(tdfhqns)]
#[test]
fn a_target_is_as_old_as_the_end_of_the_run_that_last_used_it() {
    let age = std::cell::Cell::new(None);
    on_own_target("touch -d @0 \"$t\"", &|own, _| {
        age.set(
            fs::metadata(own)
                .unwrap()
                .modified()
                .unwrap()
                .elapsed()
                .ok(),
        )
    });
    let age = age.get().unwrap();
    assert!(age < Duration::from_secs(600), "{age:?}");
}

#[test_id(tw579qz)]
#[test]
fn a_sandbox_that_could_not_start_nextest_is_a_fault_and_no_red_branch() {
    let stub = format!("exit {}", gate::compose::NO_NEXTEST_RC);
    let (lines, _) = sandboxed_unit_run(&[], &stub);
    let last = lines.last().unwrap();
    assert!(
        last.starts_with("VERDICT FAULT rc=2 ") && last.contains(" reason=unit-no-nextest "),
        "{lines:?}"
    );
}

#[test_id(tc60liy)]
#[test]
fn a_sandboxed_compile_longer_than_the_suite_cap_does_not_spend_it() {
    let stub = "sleep 6; echo built > \"$tree/target/unit-tests.built\"";
    let (lines, record) = sandboxed_unit_run(&[("SPIRA_TESTENV_SUITE_CAP", "5")], stub);
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("VERDICT GREEN ran=1 slot_wait=0s "),
        "{lines:?}"
    );
    assert!(
        record.as_deref().is_some_and(|r| r.starts_with("ok ")),
        "{record:?}"
    );
}

#[test_id(tm48ky5)]
#[test]
fn a_sandboxed_compile_at_the_hang_guard_is_a_build_hang_that_leaves_no_result_record() {
    // Ends with its supervisor, which the cut kills.
    let stub =
        "n=0; while kill -0 $PPID 2>/dev/null && [ $n -lt 300 ]; do sleep 0.05; n=$((n+1)); done";
    let keys = [
        ("SPIRA_TESTENV_SUITE_CAP", "600"),
        ("SPIRA_TESTENV_BUILD_HANG_SECS", "1"),
    ];
    let (lines, record) = sandboxed_unit_run(&keys, stub);
    assert_build_hang(&lines);
    assert_eq!(record, None);
}

#[test_id(txiqru4)]
#[test]
fn under_a_deadline_the_unit_tiers_compile_does_not_spend_it() {
    let (lines, ..) = timed_unit_run_flags(
        &["--deadline", "6"],
        &[],
        Duration::from_secs(7),
        Duration::ZERO,
    );
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN ran=1"),
        "{lines:?}"
    );
}

#[test_id(tv2ntut)]
#[test]
fn under_a_deadline_unit_tests_that_outlive_it_after_the_compile_are_still_deferred() {
    let (lines, ..) = timed_unit_run_flags(
        &["--deadline", "4"],
        &[],
        Duration::ZERO,
        Duration::from_secs(20),
    );
    assert!(
        lines.last().unwrap().contains(" reason=deadline-suites "),
        "{lines:?}"
    );
}

#[test_id(tg72d3f)]
#[test]
fn under_a_deadline_a_sandboxed_compile_does_not_spend_it() {
    let stub = "sleep 6; echo built > \"$tree/target/unit-tests.built\"";
    let (lines, record) = sandboxed_unit_run_flags(&["--deadline", "5"], &[], stub);
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN ran=1"),
        "{lines:?}"
    );
    assert!(
        record.as_deref().is_some_and(|r| r.starts_with("ok ")),
        "{record:?}"
    );
}

// ---- the host build is outside the deadline and the cap, under the hang guard ------------

/// A host build that takes `takes` of wall time and is killed at its cutoff, as cargo is.
struct SlowBuild {
    takes: Duration,
    cap_counted: std::sync::atomic::AtomicBool,
}

impl SlowBuild {
    fn taking(secs: u64) -> Self {
        SlowBuild {
            takes: Duration::from_secs(secs),
            cap_counted: Default::default(),
        }
    }
}

impl Builder for SlowBuild {
    fn build(&self, _: &Path, _: &str, cutoff: Option<Instant>) -> Result<Duration, BuildError> {
        self.cap_counted.store(
            crate::cap::armed_here(),
            std::sync::atomic::Ordering::SeqCst,
        );
        let began = Instant::now();
        // clock-safe: the stub build's length; the Builder seam takes no clock
        while began.elapsed() < self.takes {
            // clock-safe: the real cutoff the run under test hands its builder, as cargo is killed at it
            if cutoff.is_some_and(|c| Instant::now() >= c) {
                return Err(BuildError::Deadline);
            }
            std::thread::sleep(Duration::from_millis(20)); // clock-safe: the stub build's length against the real cutoff it is handed; neither has an injectable clock
        }
        Ok(began.elapsed())
    }
}

fn assert_host_build_hang(lines: &[String], guard: u64) {
    let want = format!("batch: cargo was still building at the {guard}s hang guard (SPIRA_TESTENV_BUILD_HANG_SECS) after ");
    assert!(
        lines
            .iter()
            .any(|l| l.contains(&want)
                && l.ends_with("s — a hang, not the candidate's build failure")),
        "{lines:?}"
    );
}

/// One green suite behind `builder`'s host build. The output, the `__batch__` timing row and
/// `runner.meta`.
fn built_run(
    flags: &[&str],
    keys: &[(&str, &str)],
    builder: &SlowBuild,
) -> (Vec<String>, Option<serde_json::Value>, String) {
    built_run_on(flags, keys, builder, &|_| {})
}

/// [`built_run`] with `script` adding to the fake container's answers.
fn built_run_on(
    flags: &[&str],
    keys: &[(&str, &str)],
    builder: &SlowBuild,
    script: &dyn Fn(&crate::fixture::fake::FakeRuntime),
) -> (Vec<String>, Option<serde_json::Value>, String) {
    let at = std::sync::Mutex::new(PathBuf::new());
    let setup = |rt: &crate::fixture::fake::FakeRuntime, root: &Path| {
        *at.lock().unwrap() = root.to_path_buf();
        rt.suite("test-a.sh", 0, "TAP version 14\n1..1\nok 1 - one\n");
        script(rt);
    };
    let left = std::cell::RefCell::new((None, String::new()));
    let after = || {
        let run = at.lock().unwrap().join("run");
        let rows = admission_wait::find_file(&run, "suite-timing.jsonl")
            .map(|p| fs::read_to_string(p).unwrap())
            .unwrap_or_default();
        let batch = rows
            .lines()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .find(|v| v["suite"] == "__batch__");
        let meta = admission_wait::find_file(&run.join("batch-results"), "runner.meta")
            .map(|p| fs::read_to_string(p).unwrap())
            .unwrap_or_default();
        *left.borrow_mut() = (batch, meta);
    };
    let flags: Vec<&str> = flags
        .iter()
        .copied()
        .chain(["--suites", "test-a.sh"])
        .collect();
    let (.., lines) = admission_wait::run_flags_built(
        "none",
        "test-a.sh",
        None,
        None,
        &flags,
        "",
        keys,
        &setup,
        &after,
        builder,
    );
    let (batch, meta) = left.into_inner();
    (lines, batch, meta)
}

#[test_id(t5wgzty)]
#[test]
fn a_build_longer_than_the_setup_share_and_the_gate_cap_spends_neither_and_the_suites_verdict_stands(
) {
    let keys = [
        ("SPIRA_TESTENV_SETUP_SHARE", "40"),
        ("SPIRA_TESTENV_GATE_CAP", "2"),
    ];
    let build = SlowBuild::taking(5);
    let (lines, ..) = built_run(&["--deadline", "10"], &keys, &build);
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("VERDICT GREEN ran=1 deferred=0 (deadline 10s) slot_wait=0s "),
        "{lines:?}"
    );
    assert!(
        !build.cap_counted.load(std::sync::atomic::Ordering::SeqCst),
        "the run's cap counted during the build"
    );
}

#[test_id(tapu8lh)]
#[test]
fn a_build_still_running_at_the_hang_guard_is_a_build_hang_named_with_its_seconds() {
    let keys = [
        ("SPIRA_TESTENV_SETUP_SHARE", "20"),
        ("SPIRA_TESTENV_BUILD_HANG_SECS", "3"),
    ];
    let (lines, ..) = built_run(&["--deadline", "10"], &keys, &SlowBuild::taking(60));
    let last = lines.last().unwrap();
    assert!(
        last.starts_with("VERDICT FAULT rc=2 ran=0 reason=build-hang"),
        "{lines:?}"
    );
    assert_host_build_hang(&lines, 3);
}

#[test_id(tl9cxs1)]
#[test]
fn the_batch_rows_setup_seconds_leave_out_the_build_which_runner_meta_records() {
    let (lines, row, meta) = built_run(&["--deadline", "600"], &[], &SlowBuild::taking(4));
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN ran=1"),
        "{lines:?}"
    );
    let field = |k: &str| {
        row.as_ref()
            .and_then(|r| r[k].as_u64())
            .unwrap_or_else(|| panic!("no {k}: {row:?}"))
    };
    let (setup, wall) = (field("setup_secs"), field("wall_secs"));
    // However loaded the host, a run's wall holds its setup and, apart from it, its build.
    assert!(
        setup + 4 <= wall,
        "setup_secs {setup} of {wall}s wall counts the 4s build"
    );
    let excused = field("excused_secs");
    assert!(
        excused >= 4,
        "excused_secs {excused} leaves out part of the 4s build"
    );
    assert!(
        setup + excused <= wall,
        "setup_secs {setup} + excused_secs {excused} exceed {wall}s wall"
    );
    assert!(meta.lines().any(|l| l == "build_wall_s=4"), "{meta}");
}

#[test_id(toaicv5)]
#[test]
fn a_trial_cut_at_its_setup_share_still_records_the_seconds_it_excused() {
    let cut_at_up = |rt: &crate::fixture::fake::FakeRuntime| {
        rt.testenv_rc
            .lock()
            .unwrap()
            .insert("up".into(), crate::runtime::RC_DEADLINE);
    };
    let (lines, row, _) = built_run_on(
        &["--deadline", "600"],
        &[],
        &SlowBuild::taking(2),
        &cut_at_up,
    );
    let field = |k: &str| {
        row.as_ref()
            .and_then(|r| r[k].as_u64())
            .unwrap_or_else(|| panic!("no {k}: {row:?} {lines:?}"))
    };
    assert_eq!(field("rc"), 2, "{row:?}");
    let (setup, excused, wall) = (
        field("setup_secs"),
        field("excused_secs"),
        field("wall_secs"),
    );
    assert!(
        excused >= 2,
        "excused_secs {excused} leaves out part of the 2s build"
    );
    assert!(
        setup + excused <= wall,
        "setup_secs {setup} + excused_secs {excused} exceed {wall}s wall"
    );
}

#[test_id(ta5k0j2)]
#[test]
fn without_a_deadline_the_host_build_is_outside_the_suite_cap_and_under_the_same_hang_guard() {
    let build = SlowBuild::taking(3);
    let (lines, ..) = built_run(&[], &[("SPIRA_TESTENV_SUITE_CAP", "600")], &build);
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("VERDICT GREEN ran=1 slot_wait=0s "),
        "{lines:?}"
    );
    assert!(
        !build.cap_counted.load(std::sync::atomic::Ordering::SeqCst),
        "the suite cap counted during the build"
    );
    let (lines, ..) = built_run(
        &[],
        &[("SPIRA_TESTENV_BUILD_HANG_SECS", "1")],
        &SlowBuild::taking(60),
    );
    assert!(
        lines
            .last()
            .unwrap()
            .starts_with("VERDICT FAULT rc=2 ran=0 reason=build-hang"),
        "{lines:?}"
    );
    assert_host_build_hang(&lines, 1);
}

#[test_id(t11y1jt)]
#[test]
fn in_a_mixed_selection_the_unit_script_runs_with_no_suite_beside_it() {
    let (.., lines) = admission_wait::run_flags(
        "none",
        "unit-tests.sh,test-a.sh",
        None,
        None,
        &["--suites", "test-a.sh,unit-tests.sh"],
        "",
    );
    assert!(lines.iter().any(|l| l.contains("draining for exclusive suite unit-tests.sh (the suite cap stands still while it compiles)")), "{lines:?}");
}

#[test_id(tbvge1g)]
#[test]
fn a_unit_runs_clean_report_is_pushed_under_mode_unit_tests_and_its_copy_removed() {
    let d = testkit::TempDir::new("unit-clean-push");
    let copy = d.path().join(crate::unit::CLEAN_REPORT_REL);
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    fs::write(&copy, r#"{"at":"2026-09-29T19:18:40.000000000Z","rc":0,"acts":[{"branch":"whole-workspace","cause":"missing-record","inputs":[],"crates":[],"bytes":9,"files":1}]}"#).unwrap();
    let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
    let sink = spira_otel::metrics::MetricsSink::new(
        Some(&addr),
        "build-dir",
        std::time::Duration::from_secs(2),
    );
    crate::unit::push_clean_report(d.path(), "unit-volume", "spira/some-branch", "spira", &sink);
    let body = h.join().unwrap();
    for want in [
        "build_dir_clean_bytes",
        "mode",
        "unit-tests",
        "unit-volume",
        "spira/some-branch",
    ] {
        assert!(body.contains(want), "{want} missing from the push");
    }
    assert!(
        !copy.exists(),
        "a read copy is removed, so no later run pushes it again"
    );
}

#[test_id(tmn7x2k)]
#[test]
fn a_named_marked_test_is_run_again_in_a_container_that_can_run_it() {
    let name = "needs_a_backend";
    let kept = testkit::TempDir::new("testenv-container-again");
    let id = format!("a::it m::{name}::needs_nested_containers::t000000");
    let skip = format!("        SKIP [         ] (───) {id}\n     Summary [   0.010s] 0 tests run: 0 passed, 1 skipped\n");
    let pass = format!("        PASS [   0.010s] (1/1) {id}\n     Summary [   0.010s] 1 test run: 1 passed, 0 skipped\n");
    let lines = container_unit_run_answering(
        "unit-tests.sh",
        &["--tests", name],
        &[],
        None,
        name,
        &|_| {},
        move |run| {
            let nested = run.contains("--run-ignored all");
            (0, if nested { pass.clone() } else { skip.clone() })
        },
        kept.path(),
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains(&format!("--tests {name} ran 1 test(s)"))),
        "{lines:#?}"
    );
    assert!(
        lines.last().unwrap().starts_with("VERDICT GREEN"),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("already passed")),
        "{lines:#?}"
    );
}
