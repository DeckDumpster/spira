#![allow(clippy::type_complexity)]
//! Test support shared by dwarf's unit tests (the whole-run tests that lived here went with
//! sp-ao9dn2: each drove real git or other programs).

use std::collections::BTreeMap;

/// Every key spira-config's own "every key declared" test fixture
/// (`spira/testlib/complete.toml`, the same document
/// `spira_config::process::fixture_toml` writes from) declares, renamed `SPIRA_*`/
/// `COCKPIT_*` — the same rename `spira_config::resolve`'s own (private) `toml_key_map`
/// applies when it builds a toml-backed `Resolved`, replicated here (not called) because
/// it is not `pub`. No file I/O, no `$SPIRA_TOML`/`$SPIRA_HOME` env, and nowhere near
/// `spira_config::process::cfg`'s own cached resolution — this builds `Conf`'s backing map
/// directly, the same shape `merge_resolved_config` would produce in production.
///
/// `pub(crate)`: `escape::tests::conf_at` builds its own `Conf` the same way and needs the
/// same base — a hand-built `Conf` whose registered keys are simply absent now under-
/// resolves them to 0/"" (`Conf::i`/`Conf::s` carry no Rust-side default any more, per Ryan
/// 2026-10-05: one source of config), which is a silent behaviour change for whichever one
/// of this file's many fixtures does not also move onto this same base.
pub(crate) fn complete_vars() -> BTreeMap<String, String> {
    let doc = spira_config::validate(&spira_config::process::complete_fixture_text())
        .expect("the complete fixture validates");
    spira_config::spira_string_map(&doc)
        .into_iter()
        .map(|(k, v)| {
            if k.starts_with("COCKPIT_") {
                (k, v)
            } else {
                (format!("SPIRA_{k}"), v)
            }
        })
        .chain(std::iter::once((
            "SPIRA_TOML".to_string(),
            spira_config::resolve::locate_home_for_process()
                .unwrap()
                .join("testlib/complete.toml")
                .display()
                .to_string(),
        )))
        .collect()
}

pub(crate) fn publish_shares(base: &std::path::Path) {
    spira_config::shares::publish(base, &spira_config::shares::Shares { jobs: 6, tests: 3 })
        .unwrap();
}

/// `Run::verdict` end to end over fakes: which directory the dirty guard reads, and whether a
/// dirty tree reaches `bead_reopen`/`requeue`. No process, no repository.
pub(crate) mod verdict_run {
    use crate::conf::{Conf, Rune};
    use crate::ledger::Ledger;
    use crate::ports::{Bd, Env, Exec, Git, Seam};
    use crate::run::{Abort, Deps, Mode, Run, State};
    use crate::seam::Snapshot;
    use crate::session::{Launcher, SessionSpec, Stop};
    use crate::util::{Out, Sink};
    use crate::worktree;
    use spira_config::SignInEntry;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    struct NoBd;
    impl Bd for NoBd {
        fn bd(&self, _: &[String]) -> Out {
            Out::ok("[]")
        }
    }
    struct Seams(Mutex<Vec<(String, Vec<String>)>>);
    impl Seam for Seams {
        fn call(&self, f: &str, a: &[String]) -> Out {
            self.0.lock().unwrap().push((f.into(), a.to_vec()));
            Out::ok("")
        }
    }
    struct Lc;
    impl Exec for Lc {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" && args.first().map(String::as_str) == Some("show") {
                return Out::ok(format!(
                    r#"{{"bead":{{"bead_id":"{}","state":"SUBMITTED"}}}}"#,
                    args[1]
                ));
            }
            Out::ok("")
        }
    }
    struct Dirty(Vec<&'static str>);
    impl Git for Dirty {
        fn git(&self, dir: &Path, args: &[&str]) -> Out {
            let dirty = self.0.iter().any(|d| Path::new(d) == dir);
            match args[0] {
                "log" => Out::ok("sp-x — the work\n"),
                "status" if dirty => Out::ok(" M f\n"),
                "diff" if dirty && args.contains(&"--name-only") => Out::ok("f\n"),
                _ => Out {
                    code: 1,
                    stdout: String::new(),
                    stderr: String::new(),
                },
            }
        }
    }
    struct NoLaunch;
    impl Launcher for NoLaunch {
        fn run(&self, _: &SessionSpec, _: &Stop) -> i32 {
            0
        }
    }
    #[derive(Default)]
    struct Mute(Mutex<Vec<String>>);
    impl Sink for Mute {
        fn out(&self, line: &str) {
            self.0.lock().unwrap().push(line.to_string());
        }
        fn err(&self, _: &str) {}
    }

    /// Runs `verdict()` for a SUBMITTED restricted bead whose own worktree is `/w/own` and
    /// whose shared checkout is `/shared`; returns the bead_reopen calls and the requeue cause.
    pub(crate) fn run(dirty_dirs: Vec<&'static str>) -> (Vec<Vec<String>>, Option<String>) {
        let seam = Seams(Default::default());
        let cause = with_run(&NoBd, &seam, Dirty(dirty_dirs), "", |r| {
            r.verdict();
            r.s.requeue_cause.clone()
        });
        let reopens = seam
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(f, _)| f == "bead_reopen")
            .map(|(_, a)| a.clone())
            .collect();
        (reopens, cause)
    }

    fn with_run<T>(
        bd: &dyn Bd,
        seam: &Seams,
        git: Dirty,
        claimed_raw: &str,
        f: impl FnOnce(&mut Run) -> T,
    ) -> T {
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_ALLOW_PROD_DIRTY".into(), String::new());
        with_run_over(vars, bd, git, &Lc, &|| 0, seam, claimed_raw, f)
    }

    #[allow(clippy::too_many_arguments)]
    fn with_run_over<T>(
        vars: BTreeMap<String, String>,
        bd: &dyn Bd,
        git: Dirty,
        exec: &dyn Exec,
        clock: &(dyn Fn() -> i64 + Sync),
        seam: &Seams,
        claimed_raw: &str,
        f: impl FnOnce(&mut Run) -> T,
    ) -> T {
        with_run_sink(
            vars,
            bd,
            git,
            exec,
            clock,
            seam,
            &Mute::default(),
            claimed_raw,
            f,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_run_sink<T>(
        vars: BTreeMap<String, String>,
        bd: &dyn Bd,
        git: Dirty,
        exec: &dyn Exec,
        clock: &(dyn Fn() -> i64 + Sync),
        seam: &dyn Seam,
        sink: &dyn Sink,
        claimed_raw: &str,
        f: impl FnOnce(&mut Run) -> T,
    ) -> T {
        with_run_launching(
            vars,
            bd,
            git,
            exec,
            clock,
            seam,
            sink,
            &NoLaunch,
            claimed_raw,
            f,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_run_launching<T>(
        vars: BTreeMap<String, String>,
        bd: &dyn Bd,
        git: impl Git,
        exec: &dyn Exec,
        clock: &(dyn Fn() -> i64 + Sync),
        seam: &dyn Seam,
        sink: &dyn Sink,
        launcher: &dyn Launcher,
        claimed_raw: &str,
        f: impl FnOnce(&mut Run) -> T,
    ) -> T {
        let mut vars = vars;
        vars.entry("SPIRA_LC_SOCKET".into())
            .and_modify(|v| {
                if v.is_empty() {
                    *v = "w/lc.sock".into()
                }
            })
            .or_insert_with(|| "w/lc.sock".into());
        let original = vars.clone();
        let conf = Conf::new(
            &Snapshot {
                vars,
                ..Default::default()
            },
            Path::new("h/spira"),
        );
        let rune = Rune::from_vars("builder", &Default::default());
        let env = Env::new(original, Default::default());
        let stop = Arc::new(Stop::default());
        let mut r = Run {
            d: Deps {
                bd,
                seam,
                git: &git,
                exec,
                launcher,
                sink,
                env: &env,
                clock,
                sleep: &|_| {},
                readers: &crate::restrict::NoReaders,
            },
            ledger: Ledger {
                path: PathBuf::from("nonexistent/ledger"),
                dry: true,
            },
            conf,
            rune,
            snap: Snapshot::default(),
            mode: Mode::DryRun,
            pid: 1,
            own_unit: String::new(),
            t0: 0,
            bus: spira_pub::report::Bus::Off,
            claim_bin: String::new(),
            stop,
            hb_shutdown: Arc::new(AtomicBool::new(false)),
            hb_done: Arc::new(AtomicBool::new(false)),
            rune_file: PathBuf::new(),
            s: State {
                bead: "sp-x".into(),
                branch: "b".into(),
                repo: PathBuf::from("repo"),
                work: Some(PathBuf::from("w/own")),
                lc_model_restricted: true,
                claimed_raw: claimed_raw.into(),
                ..Default::default()
            },
        };
        f(&mut r)
    }

    /// A store whose claim applies: `spira-claim stack` answers `proposal`, the claimed row
    /// carries `holds`, and `spira-claim rejections` answers `rejections`.
    #[derive(Default)]
    struct Claimable {
        proposal: &'static str,
        holds: &'static [&'static str],
        rejections: &'static str,
        holder: Mutex<String>,
        /// The session ends unsubmitted at a branch tip stuck for this many exits.
        stuck_streak: Option<&'static str>,
        /// The `thrash_streak_bump` seam counts like the real counter: by the item's own work.
        count_by_own_work: bool,
        disposition: Option<&'static str>,
        streak_identities: Mutex<Vec<String>>,
        /// The row's state once it leaves WORKING, and when its ask hold was last raised.
        left: Mutex<Option<&'static str>>,
        /// What the `lc_claim_bead` seam call exits with.
        claim_rc: i32,
        /// The stderr `spira-claim write-event` fails with.
        write_event_error: Option<&'static str>,
        ask_since: Mutex<i64>,
        calls: Mutex<Vec<Vec<String>>>,
    }
    impl Claimable {
        fn record(&self, prog: &str, args: &[String]) {
            self.calls.lock().unwrap().push(
                std::iter::once(prog.to_string())
                    .chain(args.iter().cloned())
                    .collect(),
            );
        }
        fn called(&self, head: &[&str]) -> Vec<Vec<String>> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.len() >= head.len() && c.iter().zip(head).all(|(a, b)| a == b))
                .cloned()
                .collect()
        }
    }
    impl Exec for Claimable {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            self.record(prog, args);
            match (prog, args.first().map(String::as_str)) {
                ("spira-claim", Some("stack")) => Out::ok(self.proposal),
                ("spira-claim", Some("write-event")) if self.write_event_error.is_some() => Out { code: 1, stderr: self.write_event_error.unwrap_or_default().into(), ..Default::default() },
                ("spira-claim", Some("rejections")) => Out::ok(self.rejections),
                ("spira-claim", Some("select")) => Out::ok("-\t-\t-\t-\t-\tsp-x\n"),
                ("spira-lc", Some("list")) => Out::ok("[]"),
                ("spira-lc", Some("show")) => Out::ok(serde_json::json!({"bead": {"bead_id": "sp-x", "state": if self.holder.lock().unwrap().is_empty() { "READY" } else { self.left.lock().unwrap().unwrap_or("WORKING") }, "holder": *self.holder.lock().unwrap(), "holds": self.holds, "ask_since": self.ask_since.lock().unwrap().to_string(), "disposition": self.disposition.unwrap_or(""), "disposition_note": "stalled"}}).to_string()),
                _ => Out::ok(""),
            }
        }
    }
    impl Seam for Claimable {
        fn call(&self, f: &str, a: &[String]) -> Out {
            self.record(f, a);
            if f == "lc_claim_bead" {
                *self.holder.lock().unwrap() = a[1].clone();
                return Out {
                    code: self.claim_rc,
                    ..Default::default()
                };
            }
            if self.count_by_own_work {
                if f == "lc_bead_verified" {
                    return Out {
                        code: 1,
                        ..Default::default()
                    };
                }
                if f == "thrash_streak_bump" {
                    let identity = if a[1] == a[3] {
                        String::new()
                    } else {
                        a[1].clone()
                    };
                    let mut seen = self.streak_identities.lock().unwrap();
                    seen.push(identity.clone());
                    return Out::ok(seen.iter().filter(|i| **i == identity).count().to_string());
                }
            }
            match (self.stuck_streak, f) {
                (Some(_), "lc_bead_verified") => {
                    return Out {
                        code: 1,
                        ..Default::default()
                    }
                }
                (Some(n), "thrash_streak_bump") => return Out::ok(n),
                _ => {}
            }
            Out::ok("")
        }
    }

    const UNSTACKED: &str = r#"{"claimable":true,"stack":{},"stack_depth":0,"stack_max_depth":4}"#;

    /// `Run::claim()` of sp-x as `dwarf direct`; returns the log lines and the ledger. The run
    /// ends at the repository lookup, past every gate that could turn the claim away.
    fn directed_claim(store: &Claimable) -> (Vec<String>, String) {
        directed_claim_then(store, |_| {})
    }

    fn directed_claim_then(
        store: &Claimable,
        then: impl FnOnce(&mut Run),
    ) -> (Vec<String>, String) {
        let dir = testkit::TempDir::new("dwarf-directed-claim");
        let mode = Mode::Directed(crate::direct::Direct {
            bead: "sp-x".into(),
            by: "concierge".into(),
            reason: "loop fix".into(),
            replaced: None,
        });
        claim_in(
            store,
            &CountingBd(Default::default()),
            dir.path(),
            mode,
            then,
        )
    }

    /// `Run::claim()` in `mode` with `run` as SPIRA_RUN.
    fn claim_in(
        store: &Claimable,
        bd: &dyn Bd,
        run: &Path,
        mode: Mode,
        then: impl FnOnce(&mut Run),
    ) -> (Vec<String>, String) {
        claim_prepared(store, bd, run, mode, |_| {}, then)
    }

    fn claim_prepared(
        store: &Claimable,
        bd: &dyn Bd,
        run: &Path,
        mode: Mode,
        before: impl FnOnce(&mut Run),
        then: impl FnOnce(&mut Run),
    ) -> (Vec<String>, String) {
        claim_prepared_over(store, bd, Dirty(vec![]), run, mode, before, then)
    }

    #[allow(clippy::too_many_arguments)]
    fn claim_prepared_over(
        store: &Claimable,
        bd: &dyn Bd,
        git: impl Git,
        run: &Path,
        mode: Mode,
        before: impl FnOnce(&mut Run),
        then: impl FnOnce(&mut Run),
    ) -> (Vec<String>, String) {
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), run.display().to_string());
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let ledger = run.join("dwarf-ledger.log");
        let sink = Mute::default();
        with_run_launching(
            vars,
            bd,
            git,
            store,
            &|| 0,
            store,
            &sink,
            &NoLaunch,
            "",
            |r| {
                r.mode = mode;
                before(r);
                r.claim_bin = "spira-claim".into();
                r.ledger = Ledger {
                    path: ledger.clone(),
                    dry: false,
                };
                let _ = r.claim();
                then(r);
            },
        );
        let lines = sink.0.lock().unwrap().clone();
        (lines, std::fs::read_to_string(&ledger).unwrap_or_default())
    }

    fn assert_claim_kept(store: &Claimable, ledger: &str) {
        assert!(
            store.called(&["release_own_claim"]).is_empty()
                && store.called(&["spira-lc", "unclaim"]).is_empty(),
            "{:?}",
            store.calls.lock().unwrap()
        );
        assert!(
            ledger.contains("unmapped-repo"),
            "positive control: the claim reached the repository lookup\n{ledger}"
        );
    }

    fn assert_requeued_unjudged(store: &Claimable, status: &str) {
        assert_eq!(
            store.called(&["bump_requeue"]),
            vec![vec![
                "bump_requeue".to_string(),
                "sp-x".into(),
                format!("unjudged-{status}")
            ]],
            "{:?}",
            store.calls.lock().unwrap()
        );
    }

    fn assert_released_unjudged(store: &Claimable, status: &str) {
        assert!(
            !store.called(&["release_own_claim"]).is_empty(),
            "{:?}",
            store.calls.lock().unwrap()
        );
        assert_requeued_unjudged(store, status);
    }

    #[test_id(tq4m9ke)]
    #[test]
    fn a_session_is_offered_only_its_runes_tools_and_refused_unlisted_calls_only_when_enforced() {
        let argv = |vars: &[(&str, &str)]| {
            let declared = vars
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            with_run(&NoBd, &Seams(Default::default()), Dirty(vec![]), "", |r| {
                r.rune = Rune::from_vars("builder", &declared);
                r.s.model_override = Some("m".into());
                r.claude_argv(Path::new("sys.md")).unwrap()
            })
        };
        let after = |a: &[String], flag: &str| {
            a.iter()
                .position(|x| x == flag)
                .and_then(|i| a.get(i + 1))
                .cloned()
        };
        let skip = "--dangerously-skip-permissions".to_string();

        let enforced = argv(&[
            ("RUNE_PERMISSIONS", "enforced"),
            ("RUNE_TOOLS", "Read,Write(./**)"),
            ("RUNE_DENIED_TOOLS", "Bash(cargo*)"),
        ]);
        for (flag, value) in [
            ("--permission-mode", "dontAsk"),
            ("--add-dir", "/"),
            ("--allowedTools", "Read,Write(./**)"),
            ("--disallowedTools", "Bash(cargo*)"),
        ] {
            assert_eq!(after(&enforced, flag).as_deref(), Some(value), "{flag}");
        }
        assert!(!enforced.contains(&skip), "{enforced:?}");
        assert_eq!(
            after(&enforced, "--tools").as_deref(),
            Some("Edit,Read,Skill,Write")
        );
        assert!(enforced.contains(&"--strict-mcp-config".to_string()));
        let settings: serde_json::Value =
            serde_json::from_str(&after(&enforced, "--settings").unwrap()).unwrap();
        assert_eq!(settings["disableBundledSkills"], true);
        assert_eq!(settings["syncClaudeAiSkills"], false);
        assert_eq!(settings["skillOverrides"]["plugin-authoring"], "off");
        assert_eq!(settings["env"]["ENABLE_CLAUDEAI_MCP_SERVERS"], "false");

        let graph = argv(&[
            ("RUNE_TOOLS", "Bash(git log*),Bash(ls*),TodoWrite"),
            ("RUNE_PROJECT_INSTRUCTIONS", "none"),
        ]);
        assert_eq!(after(&graph, "--tools").as_deref(), Some("Bash,TodoWrite"));

        let plain = argv(&[("RUNE_TOOLS", "Read")]);
        assert!(plain.contains(&skip), "{plain:?}");
        assert!(!plain.iter().any(|a| a == "--permission-mode"), "{plain:?}");
    }

    #[test_id(tc0ar5p)]
    #[test]
    fn the_dwarf_session_argv_pins_the_release_whose_hooks_it_names() {
        let dir = testkit::TempDir::new("dwarf-session-pin");
        let rel = dir.path().join("rel");
        std::fs::create_dir_all(rel.join("spira")).unwrap();
        spira_config::pin::create(&rel).unwrap();
        assert!(!spira_config::pin::pinned(&rel).unwrap());
        let argv = with_run(&NoBd, &Seams(Default::default()), Dirty(vec![]), "", |r| {
            r.conf.home = rel.join("spira");
            r.s.model_override = Some("m".into());
            r.claude_argv(Path::new("sys.md")).unwrap()
        });
        assert!(
            argv.iter().any(|a| a.contains(&rel.display().to_string())),
            "{argv:?}"
        );
        assert!(
            spira_config::pin::pinned(&rel).unwrap(),
            "the session's start holds a shared lock on the release it names"
        );
    }

    #[test_id(t67v9b4)]
    #[test]
    fn a_claim_that_raced_a_hold_is_released_as_unjudged() {
        let store = Claimable {
            proposal: UNSTACKED,
            holds: &["manual"],
            ..Default::default()
        };
        let dir = testkit::TempDir::new("dwarf-hold-raced");
        let (_, ledger) = claim_in(
            &store,
            &CountingBd(Default::default()),
            dir.path(),
            Mode::Claim,
            |_| {},
        );
        assert!(ledger.contains("status=hold-raced"), "{ledger}");
        assert_released_unjudged(&store, "hold-raced");
    }

    fn claim_with_planted(plant: impl FnOnce(&Path)) -> (Claimable, String) {
        let store = Claimable {
            proposal: UNSTACKED,
            ..Default::default()
        };
        let dir = testkit::TempDir::new("dwarf-worktree-held");
        plant(dir.path());
        let (_, ledger) = claim_in(
            &store,
            &CountingBd(Default::default()),
            dir.path(),
            Mode::Claim,
            |_| {},
        );
        (store, ledger)
    }

    #[test_id(tgap7wh)]
    #[test]
    fn a_claim_whose_bead_has_a_live_dwarf_lease_is_released_as_unjudged() {
        let (store, ledger) = claim_with_planted(|run| {
            let pf = run.join("dwarf-other-sp-x.pid");
            std::fs::write(&pf, "1").unwrap();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            strand::probe::write_lease(&pf, now + 600);
        });
        assert!(ledger.contains("status=worktree-held"), "{ledger}");
        assert_released_unjudged(&store, "worktree-held");
    }

    #[test_id(tbjlg8t)]
    #[test]
    fn a_claim_whose_bead_has_a_live_hold_is_released_as_unjudged() {
        let (store, ledger) = claim_with_planted(|run| {
            std::fs::write(run.join("hold-sp-x.pid"), std::process::id().to_string()).unwrap()
        });
        assert!(ledger.contains("status=worktree-held"), "{ledger}");
        assert_released_unjudged(&store, "worktree-held");
    }

    #[test_id(t5ly3yx)]
    #[test]
    fn a_process_in_the_worktree_without_a_holder_pidfile_does_not_hold_the_claim() {
        let dir = testkit::TempDir::new("dwarf-occupant-unread");
        let work = dir.path().join("worktree").join("sp-x");
        std::fs::create_dir_all(&work).unwrap();
        let mut occupant = std::process::Command::new("sleep")
            .arg("60")
            .current_dir(&work)
            .spawn()
            .unwrap();
        let store = Claimable {
            proposal: UNSTACKED,
            ..Default::default()
        };
        let before = std::cell::Cell::new(None);
        let mut reads = 0;
        let (_, ledger) = claim_prepared(
            &store,
            &CountingBd(Default::default()),
            dir.path(),
            Mode::Claim,
            |_| before.set(ports::thread_read_calls()),
            |_| {
                reads =
                    ports::read_calls_since(before.get().expect("thread io is readable")).unwrap();
            },
        );
        occupant.kill().unwrap();
        occupant.wait().unwrap();
        assert!(!ledger.contains("worktree-held"), "{ledger}");
        assert!(reads <= 50, "the whole claim measured 10 read calls over the run directory's own files; a per-pid walk would add one per process: {reads} reads");
    }

    #[test_id(twq9om3)]
    #[test]
    fn a_claim_whose_row_does_not_read_held_is_released_as_unjudged() {
        let store = Claimable {
            proposal: UNSTACKED,
            left: Mutex::new(Some("REWORK")),
            ..Default::default()
        };
        let (lines, _) = directed_claim(&store);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("claim-error") && l.contains("not starting a session")),
            "{lines:?}"
        );
        assert_released_unjudged(&store, "claim-error");
    }

    #[test_id(tf145fu)]
    #[test]
    fn a_claim_bd_has_no_record_of_is_released_as_unjudged() {
        let store = Claimable {
            proposal: UNSTACKED,
            ..Default::default()
        };
        let dir = testkit::TempDir::new("dwarf-no-record");
        let (lines, _) = claim_in(&store, &NoBd, dir.path(), Mode::Claim, |_| {});
        assert!(
            lines.iter().any(|l| l.contains("bd returned no record")),
            "{lines:?}"
        );
        assert_released_unjudged(&store, "claim-error");
    }

    #[test_id(tozbg1k)]
    #[test]
    fn a_claim_without_a_required_build_spec_is_released_as_unjudged() {
        let store = Claimable::default();
        let sink = Mute::default();
        with_run_sink(
            crate::tests::complete_vars(),
            &CountingBd(Default::default()),
            Dirty(vec![]),
            &store,
            &|| 0,
            &store,
            &sink,
            "",
            |r| {
                r.ledger = Ledger {
                    path: PathBuf::from("nonexistent/ledger"),
                    dry: true,
                };
                r.rune.requires_build_spec = true;
                let row =
                    crate::bd::first_row(r#"{"id":"sp-x","description":"no section"}"#).unwrap();
                let claimed = crate::claim::Claimed {
                    id: "sp-x".into(),
                    repo: String::new(),
                    row,
                    raw: String::new(),
                };
                assert_eq!(r.build_spec_gate(&claimed), Some(0));
            },
        );
        assert_released_unjudged(&store, "no-build-spec");
        let logged = sink.0.lock().unwrap().join("\n");
        for said in ["the deliverable", "the component", "the behaviour"] {
            assert!(logged.contains(said), "no {said:?} in {logged}");
        }
    }

    /// `park_unmapped` releases inside lib.sh, so only the requeue is visible here.
    #[test_id(tj60tjd)]
    #[test]
    fn a_claim_naming_an_unmapped_repository_is_requeued_as_unjudged() {
        let store = Claimable {
            proposal: UNSTACKED,
            ..Default::default()
        };
        let (_, ledger) = directed_claim(&store);
        assert_claim_kept(&store, &ledger);
        assert_eq!(store.called(&["park_unmapped"]).len(), 1);
        assert_requeued_unjudged(&store, "unmapped-repo");
    }

    #[test_id(tmy5vpp)]
    #[test]
    fn a_second_claim_naming_a_repository_already_refused_is_requeued_without_another_park() {
        let run = testkit::TempDir::new("dwarf-unmapped-twice");
        let claim_once = || {
            let store = Claimable {
                proposal: UNSTACKED,
                ..Default::default()
            };
            let mode = Mode::Directed(crate::direct::Direct {
                bead: "sp-x".into(),
                by: "concierge".into(),
                reason: "loop fix".into(),
                replaced: None,
            });
            claim_in(
                &store,
                &CountingBd(Default::default()),
                run.path(),
                mode,
                |_| {},
            );
            store.called(&["park_unmapped"]).len()
        };
        assert_eq!(claim_once(), 1);
        assert_eq!(
            claim_once(),
            0,
            "a second item for the same repository was parked again"
        );
        let recorded = spira_config::start_refusal::read_all(run.path());
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert_eq!(recorded[0].kind, spira_config::start_refusal::Kind::Repo);
    }

    type ClaimedRepoView = (Option<String>, String, String);

    struct RepoBd(&'static str);
    impl Bd for RepoBd {
        fn bd(&self, a: &[String]) -> Out {
            match a.first().map(String::as_str) {
                Some("show") => Out::ok(format!(r#"[{{"id":"sp-x","labels":["{}"]}}]"#, self.0)),
                _ => Out::ok("[]"),
            }
        }
    }

    /// A directed claim of an item naming `repo:x` under a config declaring `[repo.x]`, with a map
    /// file holding `map_row` when given: the log, the ledger, the checkout it works at, and what
    /// `Registry::from_env_checkout` answers for `x` over the same snapshot. The config is named
    /// in the dwarf's snapshot only, never exported.
    fn claimed_repo(map_row: Option<&str>) -> (Vec<String>, String, PathBuf, ClaimedRepoView) {
        let work = testkit::TempDir::new("dwarf-toml-registry");
        let (toml_checkout, map_checkout) = (work.path().join("x"), work.path().join("y"));
        for c in [&toml_checkout, &map_checkout] {
            std::fs::create_dir_all(c.join(".git")).unwrap();
        }
        let map_file = work.path().join("repos.map");
        if let Some(row) = map_row {
            std::fs::write(
                &map_file,
                row.replace("MAPPED", &map_checkout.display().to_string()),
            )
            .unwrap();
        }
        let over = format!(
            "[spira]\nrepo_map = \"{}\"\n[repo.x]\npath = \"{}\"\nmode = \"queue.local\"\nbase = \"local/main\"\n",
            map_file.display(),
            toml_checkout.display()
        );
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_TOML".into(), spec_over(work.path(), &over));
        vars.insert("SPIRA_RUN".into(), work.path().display().to_string());
        vars.remove("SPIRA_REPO_MAP");
        let store = Claimable {
            proposal: UNSTACKED,
            ..Default::default()
        };
        let sink = Mute::default();
        let ledger = work.path().join("dwarf-ledger.log");
        let seen = Mutex::new((PathBuf::new(), ClaimedRepoView::default()));
        with_run_launching(
            vars,
            &RepoBd("repo:x"),
            Dirty(vec![]),
            &store,
            &|| 0,
            &store,
            &sink,
            &NoLaunch,
            "",
            |r| {
                r.mode = Mode::Directed(crate::direct::Direct {
                    bead: "sp-x".into(),
                    by: "concierge".into(),
                    reason: "loop fix".into(),
                    replaced: None,
                });
                r.claim_bin = "spira-claim".into();
                r.ledger = Ledger {
                    path: ledger.clone(),
                    dry: false,
                };
                let _ = r.claim();
                let reg =
                    spira_config::repos::Registry::from_env_checkout(r.conf.v.clone(), r.home());
                *seen.lock().unwrap() = (
                    r.s.repo.clone(),
                    (reg.root("x"), reg.land("x"), reg.home_repo().to_string()),
                );
            },
        );
        let lines = sink.0.lock().unwrap().clone();
        let (repo, view) = seen.into_inner().unwrap();
        (
            lines,
            std::fs::read_to_string(&ledger).unwrap_or_default(),
            repo,
            view,
        )
    }

    #[test_id(tr3gtml)]
    #[test]
    fn a_claim_naming_a_repository_only_the_toml_declares_works_it_at_that_checkout() {
        let (lines, ledger, repo, view) = claimed_repo(None);
        assert_eq!(
            view.0.clone().map(PathBuf::from),
            Some(repo.clone()),
            "{view:?}"
        );
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("does not resolve to a checkout")),
            "{lines:?}"
        );
        assert!(!ledger.contains("unmapped-repo"), "{ledger}");
        assert!(repo.ends_with("x"), "{repo:?}");
    }

    #[test_id(tr3mapd)]
    #[test]
    fn a_claim_resolves_a_repository_from_the_map_file_when_one_exists() {
        let (lines, _, repo, view) = claimed_repo(Some("x | MAPPED | queue.local | local/main\n"));
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("does not resolve to a checkout")),
            "{lines:?}"
        );
        assert!(repo.ends_with("y"), "{repo:?}");
        assert_eq!(view.0.clone().map(PathBuf::from), Some(repo), "{view:?}");
    }

    #[test_id(tf9lqjz)]
    #[test]
    fn a_directed_claim_is_sent_unstacked_past_a_blocked_stack_proposal() {
        let store = Claimable {
            proposal: r#"{"claimable":false,"reason":"Blocked { on: \"sp-p\" }"}"#,
            ..Default::default()
        };
        let (lines, ledger) = directed_claim(&store);
        let sent = store.called(&["lc_claim_bead"]);
        assert_eq!(sent.len(), 1, "{lines:?}");
        assert_eq!((sent[0][1].as_str(), sent[0][4].as_str()), ("sp-x", "{}"));
        assert!(
            sent[0].get(8).is_some_and(|d| d.contains("concierge")),
            "{sent:?}"
        );
        assert_claim_kept(&store, &ledger);
    }

    #[test_id(tj11ijt)]
    #[test]
    fn a_claim_sends_the_sign_in_directory_as_its_ninth_argument_and_empty_on_the_default_sign_in()
    {
        let sent_for = |dir: Option<&str>| {
            let store = Claimable {
                proposal: UNSTACKED,
                ..Default::default()
            };
            let tmp = testkit::TempDir::new("dwarf-claim-account");
            let mode = Mode::Directed(crate::direct::Direct {
                bead: "sp-x".into(),
                by: "concierge".into(),
                reason: "loop fix".into(),
                replaced: None,
            });
            claim_prepared(
                &store,
                &CountingBd(Default::default()),
                tmp.path(),
                mode,
                |r| r.s.claude_config_dir = dir.map(Into::into),
                |_| {},
            );
            store.called(&["lc_claim_bead"])
        };
        let (on, default) = (sent_for(Some("x/acct")), sent_for(None));
        assert_eq!((on.len(), default.len()), (1, 1));
        assert_eq!((on[0].len(), on[0][9].as_str()), (10, "x/acct"));
        assert_eq!((default[0].len(), default[0][9].as_str()), (10, ""));
    }

    #[test_id(t4pqsut)]
    #[test]
    fn only_a_claim_confirmed_after_a_lost_reply_has_its_claimed_fact_written_by_the_dwarf() {
        let lost = Claimable {
            proposal: UNSTACKED,
            claim_rc: 2,
            write_event_error: Some("store down\nmore"),
            ..Default::default()
        };
        let (lines, ledger) = directed_claim(&lost);
        assert_claim_kept(&lost, &ledger);
        assert_eq!(
            lines
                .iter()
                .filter(|l| l.contains("sp-x")
                    && l.contains("claimed fact was not written (store down)"))
                .count(),
            1,
            "{lines:?}"
        );
        let holder = lost.holder.lock().unwrap().clone();
        assert_eq!(
            lost.called(&["spira-claim", "write-event"]),
            vec![[
                "spira-claim",
                "write-event",
                "sp-x",
                "claimed",
                holder.as_str()
            ]
            .map(String::from)
            .to_vec()]
        );

        let answered = Claimable {
            proposal: UNSTACKED,
            ..Default::default()
        };
        let (_, ledger) = directed_claim(&answered);
        assert_claim_kept(&answered, &ledger);
        assert!(
            answered.called(&["spira-claim", "write-event"]).is_empty(),
            "lc_claim_bead has already written this claim's fact"
        );

        let unheld = Claimable {
            proposal: UNSTACKED,
            claim_rc: 2,
            left: Mutex::new(Some("REWORK")),
            ..Default::default()
        };
        directed_claim(&unheld);
        assert_eq!(
            unheld.called(&["lc_claim_bead"]).len(),
            1,
            "positive control: the claim was sent"
        );
        assert!(
            unheld.called(&["spira-claim", "write-event"]).is_empty(),
            "a claim that was never won has no fact"
        );
    }

    #[test_id(tbvnrsy)]
    #[test]
    fn a_directed_claim_keeps_a_held_row_and_its_claim_line_names_the_holds() {
        let store = Claimable {
            proposal: UNSTACKED,
            holds: &["manual"],
            ..Default::default()
        };
        let (lines, ledger) = directed_claim(&store);
        assert_claim_kept(&store, &ledger);
        assert!(!ledger.contains("hold-raced"), "{ledger}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains("directed claim of sp-x keeps its manual hold(s)")),
            "{lines:?}"
        );
    }

    #[test_id(tzrnapi)]
    #[test]
    fn a_directed_claim_past_the_escalation_ceiling_is_kept_and_not_held() {
        let store = Claimable {
            proposal: UNSTACKED,
            rejections: r#"{"rejections":9,"stronger_rejections":9,"history":[]}"#,
            ..Default::default()
        };
        let (lines, ledger) = directed_claim(&store);
        assert_claim_kept(&store, &ledger);
        assert!(
            store.called(&["spira-lc", "hold"]).is_empty() && !ledger.contains("escalation-hold"),
            "{ledger}"
        );
        assert!(
            lines
                .iter()
                .any(|l| l.contains("escalation-ceiling") && l.contains("directed")),
            "{lines:?}"
        );
    }

    fn manual_hold_argv(store: &Claimable) -> Vec<String> {
        let holds: Vec<_> = store
            .called(&["spira-lc", "hold"])
            .into_iter()
            .filter(|c| c[3] == "manual")
            .collect();
        assert_eq!(holds.len(), 1, "{:?}", store.calls.lock().unwrap());
        holds[0].clone()
    }

    #[test_id(tiu3lsm)]
    #[test]
    fn the_escalation_ceiling_hold_is_placed_as_a_sequencing_hold() {
        let store = Claimable {
            proposal: UNSTACKED,
            rejections: r#"{"rejections":9,"stronger_rejections":9,"history":[]}"#,
            ..Default::default()
        };
        with_run_sink(
            crate::tests::complete_vars(),
            &CountingBd(Default::default()),
            Dirty(vec![]),
            &store,
            &|| 0,
            &store,
            &Mute::default(),
            "",
            |r| {
                r.ledger = Ledger {
                    path: PathBuf::from("nonexistent/ledger"),
                    dry: true,
                };
                assert_eq!(r.escalation_gate("sp-x"), Some(0));
            },
        );
        assert!(manual_hold_argv(&store)
            .windows(2)
            .any(|w| w == ["--purpose", "sequence"]));
    }

    #[test_id(t1rp4pw)]
    #[test]
    fn a_claim_past_the_escalation_ceiling_is_released_as_unjudged() {
        let store = Claimable {
            proposal: UNSTACKED,
            rejections: r#"{"rejections":9,"stronger_rejections":9,"history":[]}"#,
            ..Default::default()
        };
        with_run_sink(
            crate::tests::complete_vars(),
            &CountingBd(Default::default()),
            Dirty(vec![]),
            &store,
            &|| 0,
            &store,
            &Mute::default(),
            "",
            |r| {
                r.ledger = Ledger {
                    path: PathBuf::from("nonexistent/ledger"),
                    dry: true,
                };
                assert_eq!(r.escalation_gate("sp-x"), Some(0));
            },
        );
        assert_released_unjudged(&store, "escalation-hold");
    }

    /// The saga of a session that made a call and ran to its own end.
    fn ran_to_its_end() -> String {
        saga::make::opened()
            + &saga::make::call("t", "Bash", serde_json::json!({}))
            + &saga::make::turn_end(saga::Outcome::Done, saga::Why::Finished, "")
    }

    #[test_id(tj7jc2h)]
    #[test]
    fn the_no_progress_streak_hold_is_placed_as_a_sequencing_hold() {
        let store = Claimable {
            proposal: UNSTACKED,
            stuck_streak: Some("99"),
            ..Default::default()
        };
        let dir = testkit::TempDir::new("dwarf-no-progress");
        let trace = dir.path().join("log");
        std::fs::write(saga::saga_path(&trace), ran_to_its_end()).unwrap();
        directed_claim_then(&store, |r| {
            r.s.logf = Some(trace.clone());
            r.s.session_started = true;
            r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
            r.teardown(0);
        });
        assert!(manual_hold_argv(&store)
            .windows(2)
            .any(|w| w == ["--purpose", "sequence"]));
    }

    /// A worktree whose HEAD is `head`, cut from the main tip `cut`.
    struct Cut {
        head: &'static str,
        cut: &'static str,
    }
    impl Git for Cut {
        fn git(&self, _: &Path, args: &[&str]) -> Out {
            match args {
                ["rev-parse", "--short", "HEAD"] => Out::ok(self.head),
                ["rev-parse", "--short", rev] => Out::ok(*rev),
                ["merge-base", ..] => Out::ok(self.cut),
                _ => Out {
                    code: 1,
                    ..Default::default()
                },
            }
        }
    }

    /// One session of sp-x ending unsubmitted at `head`, cut from main at `cut`, with `disposition`.
    fn end_of_session_without_progress(
        store: &Claimable,
        head: &'static str,
        cut: &'static str,
    ) -> Vec<String> {
        let dir = testkit::TempDir::new("dwarf-own-work-streak");
        let trace = dir.path().join("log");
        std::fs::write(saga::saga_path(&trace), ran_to_its_end()).unwrap();
        let mode = Mode::Directed(crate::direct::Direct {
            bead: "sp-x".into(),
            by: "concierge".into(),
            reason: "loop fix".into(),
            replaced: None,
        });
        claim_prepared_over(
            store,
            &CountingBd(Default::default()),
            Cut { head, cut },
            dir.path(),
            mode,
            |_| {},
            |r| {
                r.s.logf = Some(trace.clone());
                r.s.session_started = true;
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
            },
        )
        .0
    }

    #[test_id(to2oyyn)]
    #[test]
    fn two_no_progress_ends_with_no_commits_of_its_own_reach_the_cap_though_main_moved() {
        let store = Claimable {
            proposal: UNSTACKED,
            count_by_own_work: true,
            ..Default::default()
        };
        end_of_session_without_progress(&store, "aaa111", "aaa111");
        assert!(
            store
                .called(&["spira-lc", "hold"])
                .iter()
                .all(|c| c[3] == "wait"),
            "{:?}",
            store.calls.lock().unwrap()
        );
        end_of_session_without_progress(&store, "bbb222", "bbb222");
        assert!(manual_hold_argv(&store)
            .windows(2)
            .any(|w| w == ["--purpose", "sequence"]));
        assert!(
            store.called(&["mail", "send"]).len() + store.called(&["env"]).len() > 0,
            "the Concierge question was sent"
        );
    }

    #[test_id(t7mpc8o)]
    #[test]
    fn two_thrash_ends_with_no_commits_of_their_own_charge_an_attempt_though_main_moved() {
        let store = Claimable {
            proposal: UNSTACKED,
            count_by_own_work: true,
            disposition: Some("thrash"),
            ..Default::default()
        };
        let first = end_of_session_without_progress(&store, "aaa111", "aaa111");
        assert!(
            first
                .iter()
                .any(|l| l.contains("thrash-requeued — no attempt charged (streak 1")),
            "{first:?}"
        );
        let second = end_of_session_without_progress(&store, "bbb222", "bbb222");
        assert!(
            second.iter().any(|l| l.contains(
                "thrash-requeued — attempt charged (streak 2, no commits of its own unchanged"
            )),
            "{second:?}"
        );
    }

    #[test_id(tzhjh9w)]
    #[test]
    fn a_no_progress_end_after_the_branch_gained_a_commit_of_its_own_still_resets_the_streak() {
        let store = Claimable {
            proposal: UNSTACKED,
            count_by_own_work: true,
            ..Default::default()
        };
        end_of_session_without_progress(&store, "own111", "base00");
        end_of_session_without_progress(&store, "own222", "base00");
        assert!(
            store
                .called(&["spira-lc", "hold"])
                .iter()
                .all(|c| c[3] == "wait"),
            "{:?}",
            store.calls.lock().unwrap()
        );
    }

    /// The log of a directed session on an ask-held row that ends SUBMITTED, its ask hold
    /// last raised at `raised` (100 when claimed).
    fn teardown_of_an_ask_held_directed_run(raised: i64) -> Vec<String> {
        let store = Claimable {
            proposal: UNSTACKED,
            holds: &["ask"],
            ask_since: Mutex::new(100),
            ..Default::default()
        };
        directed_claim_then(&store, |r| {
            *store.left.lock().unwrap() = Some("SUBMITTED");
            *store.ask_since.lock().unwrap() = raised;
            r.s.session_started = true;
            r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
            r.teardown(0);
        })
        .0
    }

    #[test_id(twobh5b)]
    #[test]
    fn an_ask_hold_the_directed_claim_inherited_is_not_read_as_this_sessions_question() {
        let lines = teardown_of_an_ask_held_directed_run(100);
        assert!(
            !lines.iter().any(|l| l.contains("operator-wait")),
            "{lines:?}"
        );
    }

    #[test_id(tu1gb9g)]
    #[test]
    fn a_question_asked_during_a_directed_session_over_an_inherited_ask_is_still_seen() {
        let lines = teardown_of_an_ask_held_directed_run(200);
        assert!(
            lines.iter().any(|l| l.contains("operator-wait")),
            "{lines:?}"
        );
    }

    fn ready_set_call(express: Option<&str>) -> Vec<String> {
        let mut vars = super::complete_vars();
        if let Some(v) = express {
            vars.insert("SPIRA_REQUIRE_EXPRESS".into(), v.into());
        }
        let seam = Seams(Default::default());
        with_run_over(vars, &NoBd, Dirty(vec![]), &Lc, &|| 0, &seam, "", |r| {
            let _ = r.ready_set(1, std::time::Duration::ZERO);
        });
        let calls = seam.0.lock().unwrap();
        let (f, a) = calls
            .iter()
            .find(|(f, _)| f == "_dwarf_ready_set")
            .expect("ready_set called the seam")
            .clone();
        assert_eq!(f, "_dwarf_ready_set");
        a
    }

    #[test_id(tito0p4)]
    #[test]
    fn ready_set_sends_express_only_when_the_requirement_is_set_and_non_empty() {
        assert_eq!(
            ready_set_call(None),
            crate::seam::ready_set_argv("builder", false)
        );
        assert_eq!(
            ready_set_call(Some("")),
            crate::seam::ready_set_argv("builder", false)
        );
        assert_eq!(
            ready_set_call(Some("1")),
            crate::seam::ready_set_argv("builder", true)
        );
    }

    struct Quiet;
    impl Exec for Quiet {
        fn exec(&self, _: &str, _: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            Out::ok("")
        }
    }

    /// The lines `report_refused_submit` reports for `bead` at `now`, over a refused-submit log
    /// already holding `logged`: what it adds to that log.
    fn refused_submit(bead: &str, now: i64, logged: &str, reason: &str) -> Vec<String> {
        let dir = testkit::TempDir::new("dwarf-refused");
        let log = dir.path().join("dwarf-submit-refused.log");
        std::fs::write(&log, logged).unwrap();
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        with_run_over(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Quiet,
            &move || now,
            &Seams(Default::default()),
            "",
            |r| r.report_refused_submit(bead, reason),
        );
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|l| !logged.lines().any(|was| was == *l))
            .map(str::to_string)
            .collect()
    }

    struct Reaper(std::sync::Mutex<Vec<Vec<String>>>, Out);
    impl Exec for Reaper {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            self.0.lock().unwrap().push(
                std::iter::once(prog.to_string())
                    .chain(args.iter().cloned())
                    .collect(),
            );
            Out {
                code: self.1.code,
                stdout: self.1.stdout.clone(),
                stderr: self.1.stderr.clone(),
            }
        }
    }

    /// What a teardown after a `dwarf stop` says, and the calls it made, when `testenv session-reap` answers `reaped`.
    fn teardown_after_a_stop_request(reaped: Out) -> (String, Vec<Vec<String>>) {
        let release = testkit::TempDir::new("dwarf-reap-release");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        testkit::write_exe(release.join("bin/testenv"), "#!/bin/sh\n");
        let _g = testkit::env(&[(spira_config::RELEASE_ENV, release.path().to_str())]);
        let exec = Reaper(Default::default(), reaped);
        let sink = Mute::default();
        with_run_sink(
            crate::tests::complete_vars(),
            &NoBd,
            Dirty(vec![]),
            &exec,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.s.session_started = true;
                r.s.holder = "dwarf-x@7.9".into();
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.stop.record(libc::SIGTERM);
                r.teardown(0);
            },
        );
        let said = sink.0.lock().unwrap().join("\n");
        let calls = exec.0.lock().unwrap().clone();
        (said, calls)
    }

    #[test_id(tzho96l)]
    #[test]
    fn the_teardown_after_a_stop_request_removes_the_sessions_containers_by_its_bead_and_says_which_went(
    ) {
        let (said, calls) = teardown_after_a_stop_request(Out::ok(
            "removed testenv-foreign-k-1-0-unit\nremoved spira-batch-aa\n",
        ));
        assert!(
            said.contains("containers: removed spira-batch-aa")
                && said.contains("containers: removed testenv-foreign-k-1-0-unit"),
            "{said}"
        );
        let reap = calls
            .iter()
            .find(|c| c.get(1).map(String::as_str) == Some("session-reap"))
            .unwrap_or_else(|| panic!("no reap: {calls:?}"));
        assert_eq!(reap[2..4], ["--bead", "sp-x"]);
        assert_eq!(
            reap[4..6],
            ["--ending", "dwarf-x@7.9"],
            "the teardown is the session's own end"
        );
        assert!(Path::new(&reap[0]).ends_with("bin/testenv"), "{reap:?}");
    }

    #[test_id(tpm9k2d)]
    #[test]
    fn a_teardown_says_each_container_left_or_unlisted_and_goes_on() {
        for (lines, said_as) in [
            (
                "removed by-hand\nleft shared: cannot tell: whether sp-b is live: no answer\n",
                "containers: left shared: cannot tell",
            ),
            (
                "unlisted no daemon answered\n",
                "containers: could not be listed: no daemon answered",
            ),
        ] {
            let (said, _) = teardown_after_a_stop_request(Out {
                code: 1,
                stdout: lines.into(),
                stderr: String::new(),
            });
            assert!(said.contains(said_as), "{said}");
            assert!(
                said.contains("REOPENED") || said.contains("fast tier"),
                "the teardown went on: {said}"
            );
        }
    }

    #[test_id(t25re3r)]
    #[test]
    fn a_container_the_teardown_cannot_remove_is_said_and_the_teardown_goes_on() {
        let (said, _) = teardown_after_a_stop_request(Out {
            code: 1,
            stdout: "removed spira-batch-aa\nfailed testenv-foreign-k-1-0-unit\n".into(),
            stderr: String::new(),
        });
        assert!(
            said.contains("containers: could not remove testenv-foreign-k-1-0-unit")
                && said.contains("containers: removed spira-batch-aa"),
            "{said}"
        );
        assert!(
            said.contains("REOPENED") || said.contains("fast tier"),
            "the teardown went on past the failed reap: {said}"
        );
        let (said, _) = teardown_after_a_stop_request(Out {
            code: 2,
            stdout: String::new(),
            stderr: "no podman\n".into(),
        });
        assert!(
            said.contains("session containers not removed: no podman"),
            "{said}"
        );
    }

    struct Settle(std::sync::Mutex<Vec<Vec<String>>>, i32, &'static str);
    impl Exec for Settle {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog != "bead.sh" {
                return Out::ok("");
            }
            self.0.lock().unwrap().push(args.to_vec());
            Out {
                code: self.1,
                stdout: String::new(),
                stderr: self.2.into(),
            }
        }
    }

    /// A teardown of sp-x whose `bead.sh` exits `code` saying `stderr`: its `bead.sh` calls,
    /// what it logged, whether the pidfile is left, and the ledger it wrote.
    fn teardown_settling(
        code: i32,
        stderr: &'static str,
    ) -> (Vec<Vec<String>>, String, bool, String) {
        let dir = testkit::TempDir::new("dwarf-settle");
        let pidfile = dir.path().join("sp-x.pid");
        std::fs::write(&pidfile, "1").unwrap();
        let record = unit_model::fleet::start_record(&pidfile);
        std::fs::write(&record, "{}").unwrap();
        let ledger = dir.path().join("ledger");
        let exec = Settle(Default::default(), code, stderr);
        let sink = Mute::default();
        with_run_sink(
            crate::tests::complete_vars(),
            &NoBd,
            Dirty(vec![]),
            &exec,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.s.session_started = true;
                r.s.pidfile = Some(pidfile.clone());
                r.ledger = Ledger {
                    path: ledger.clone(),
                    dry: false,
                };
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
            },
        );
        let calls = exec.0.lock().unwrap().clone();
        let said = sink.0.lock().unwrap().join("\n");
        let ledger = std::fs::read_to_string(&ledger).unwrap_or_default();
        (calls, said, pidfile.exists() || record.exists(), ledger)
    }

    #[test_id(tk8mtiv)]
    #[test]
    fn a_dwarf_starting_records_who_directed_it_or_that_nobody_did() {
        let directed = Mode::Directed(crate::direct::Direct {
            bead: "sp-x".into(),
            by: "concierge".into(),
            reason: "r".into(),
            replaced: None,
        });
        let by_concierge = unit_model::fleet::Direction {
            by: "concierge".into(),
            reason: "r".into(),
        };
        for (mode, direction) in [(directed, Some(by_concierge)), (Mode::Claim, None)] {
            let dir = testkit::TempDir::new("dwarf-start-record");
            let mut vars = crate::tests::complete_vars();
            vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
            let sink = Mute::default();
            let rune = with_run_sink(
                vars,
                &NoBd,
                Dirty(vec![]),
                &Settle(Default::default(), 0, ""),
                &|| 0,
                &Seams(Default::default()),
                &sink,
                "",
                |r| {
                    r.mode = mode;
                    r.own_unit = "spira-dwarf-builder-1.service".into();
                    r.record_identity("sp-x");
                    r.f().to_string()
                },
            );
            let pidfile = dir.path().join(format!("dwarf-{rune}-sp-x.pid"));
            assert!(
                pidfile.is_file(),
                "positive control: the pidfile is written"
            );
            assert_eq!(
                spira_config::session_containers::unit_beads(
                    dir.path(),
                    "spira-dwarf-builder-1.service"
                ),
                ["sp-x"]
            );
            let written =
                std::fs::read_to_string(unit_model::fleet::start_record(&pidfile)).unwrap();
            assert_eq!(
                serde_json::from_str::<unit_model::fleet::StartRecord>(&written).unwrap(),
                unit_model::fleet::StartRecord {
                    rune,
                    unit: "spira-dwarf-builder-1.service".into(),
                    bead: Some("sp-x".into()),
                    direction,
                }
            );
        }
    }

    // covers: UC-dwarf-execution-29
    #[test_id(thist04)]
    #[test]
    fn a_reworked_items_session_appends_to_the_log_it_had_in_history() {
        let dir = testkit::TempDir::new("dwarf-history-restore");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        std::fs::write(dir.path().join("sp-x.log"), "earlier session\n").unwrap();
        spira_config::history::retire(dir.path(), "sp-x", &["sp-x.log".to_string()]).unwrap();
        assert!(!dir.path().join("sp-x.log").exists());
        let sink = Mute::default();
        with_run_sink(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Settle(Default::default(), 0, ""),
            &|| 100,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.pid = std::process::id();
                r.record_identity("sp-x");
            },
        );
        let log = std::fs::read_to_string(dir.path().join("sp-x.log")).unwrap();
        assert!(log.starts_with("earlier session\n"), "{log}");
        assert!(log.lines().count() > 1, "{log}");
    }

    #[test_id(t8q2w5n)]
    #[test]
    fn record_identity_writes_the_session_and_a_prior_sessions_teardown_keeps_a_successors_identity(
    ) {
        let dir = testkit::TempDir::new("dwarf-session-identity");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        let sink = Mute::default();
        let own_holder = spira_config::session::own_holder("dwarf-successor");
        let pidfile = dir.path().join("dwarf-builder-sp-x.pid");

        with_run_sink(
            vars.clone(),
            &NoBd,
            Dirty(vec![]),
            &Settle(Default::default(), 0, ""),
            &|| 100,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.pid = std::process::id();
                r.s.dwarf = "successor".into();
                r.s.holder = own_holder.clone();
                r.record_identity("sp-x");
            },
        );
        assert_eq!(
            std::fs::read_to_string(strand::probe::session_file(&pidfile))
                .unwrap()
                .trim(),
            own_holder
        );
        strand::probe::write_lease(&pidfile, 1);
        assert!(
            strand::probe::holder_alive(dir.path(), "sp-x"),
            "a live session stays alive even after its lease file expires"
        );

        with_run_sink(
            vars.clone(),
            &NoBd,
            Dirty(vec![]),
            &Settle(Default::default(), 0, ""),
            &|| 100,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.pid = std::process::id().wrapping_add(1);
                r.s.holder = format!("dwarf-prior@{}.1", r.pid);
                r.s.pidfile = Some(pidfile.clone());
                r.remove_identity();
            },
        );
        assert!(
            pidfile.is_file()
                && strand::probe::session_file(&pidfile).is_file()
                && strand::probe::holder_alive(dir.path(), "sp-x"),
            "a prior session finishing teardown does not delete its successor's identity"
        );

        with_run_sink(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Settle(Default::default(), 0, ""),
            &|| 100,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.pid = std::process::id();
                r.s.holder = own_holder;
                r.s.pidfile = Some(pidfile.clone());
                r.remove_identity();
            },
        );
        assert!(
            !pidfile.exists()
                && !strand::probe::session_file(&pidfile).exists()
                && !strand::probe::lease_file(&pidfile).exists(),
            "the owning session removes its own identity files"
        );
    }

    #[test_id(tz4im77)]
    #[test]
    fn the_teardown_settles_the_beads_amendments_with_the_argv_bead_sh_accepts() {
        let (calls, said, ..) = teardown_settling(0, "");
        assert_eq!(calls, [["amend", "--settle", "sp-x"]]);
        assert!(!said.contains("not settled"), "{said}");
    }

    #[test_id(tm09s8j)]
    #[test]
    fn a_failed_settle_is_logged_with_its_exit_code_and_stderr_and_the_teardown_goes_on() {
        let (_, said, pidfile_left, ledger) = teardown_settling(
            1,
            "bead: amend: could not merge am-1 into sp-x; left pending\nbead: the door refused\n",
        );
        let line = said
            .lines()
            .find(|l| l.contains("not settled"))
            .unwrap_or_else(|| panic!("no line: {said}"));
        for part in ["sp-x", "exit 1", "left pending", "the door refused"] {
            assert!(line.contains(part), "{part}: {line}");
        }
        assert!(!pidfile_left, "identity kept");
        assert!(
            ledger.contains(" done ") && ledger.contains("sp-x"),
            "{ledger}"
        );
    }

    #[test_id(ttzu41x)]
    #[test]
    fn the_end_of_a_session_removes_its_tmpdir_and_nothing_beside_it() {
        let work = testkit::TempDir::new("dwarf-tmpdir");
        let dir = Run::make_session_tmpdir(work.path()).unwrap();
        std::fs::write(dir.join("scratch"), "x").unwrap();
        let sibling = work.path().join(".runtime").join("keep");
        std::fs::write(&sibling, "y").unwrap();
        let w = work.path().to_path_buf();
        with_run(&NoBd, &Seams(Default::default()), Dirty(vec![]), "", |r| {
            r.s.work = Some(w);
            r.remove_tmpdir();
        });
        assert!(!dir.exists());
        assert!(sibling.is_file());
    }

    #[test_id(ttqtqp2)]
    #[test]
    fn a_session_exports_its_worktree_tmpdir_to_what_it_starts() {
        let work = testkit::TempDir::new("dwarf-tmpdir-export");
        let w = work.path().to_path_buf();
        let got = with_run(&NoBd, &Seams(Default::default()), Dirty(vec![]), "", |r| {
            r.export_session_tmpdir(&w);
            r.d.env.child().get("TMPDIR").cloned()
        });
        let want = Run::session_tmpdir(work.path());
        assert_eq!(got.as_deref(), Some(want.display().to_string().as_str()));
        assert!(want.is_dir() && want.starts_with(work.path()));
    }

    struct Capture(Mutex<Vec<BTreeMap<String, String>>>);
    impl Launcher for Capture {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            let mut env = spec.env.clone();
            let path = env.get("PATH").cloned().unwrap_or_default();
            if let Some(dir) = path.split(':').find(|d| d.ends_with(".bin")) {
                let linked: Vec<String> = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| {
                        let link = e.unwrap().path();
                        let target = std::fs::canonicalize(&link).unwrap();
                        format!(
                            "{}={}",
                            link.file_name().unwrap().to_string_lossy(),
                            target.display()
                        )
                    })
                    .collect();
                env.insert("LINKED_AT_LAUNCH".into(), linked.join(","));
            }
            self.0.lock().unwrap().push(env);
            0
        }
    }

    struct StackAnswer(&'static str);
    impl Exec for StackAnswer {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-claim" && args.first().map(String::as_str) == Some("stack") {
                return Out::ok(self.0);
            }
            Out::ok("")
        }
    }

    fn lead_for_proposal(answer: &'static str) -> String {
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        with_run_over(
            vars,
            &NoBd,
            Dirty(vec![]),
            &StackAnswer(answer),
            &|| 0,
            &Seams(Default::default()),
            "",
            |r| {
                r.claim_bin = "spira-claim".into();
                r.s.stack = r.stack_proposal("sp-x", "t").stack;
                r.lead_briefs(Path::new("w/own"), "head", &[])
            },
        )
    }

    #[test_id(t3ttyv4)]
    #[test]
    fn a_claim_stacked_on_a_prerequisite_tells_the_builder_in_its_task_text() {
        let lead = lead_for_proposal(
            r#"{"claimable":true,"stack":{"sp-a":"tipA"},"stack_depth":1,"stack_max_depth":4}"#,
        );
        assert!(
            lead.contains("## Stacked on unlanded work") && lead.contains("- sp-a at tipA"),
            "{lead}"
        );
        let plain = lead_for_proposal(
            r#"{"claimable":true,"stack":{},"stack_depth":0,"stack_max_depth":4}"#,
        );
        assert!(!plain.contains("Stacked on"), "{plain}");
    }

    struct RowStack(&'static str);
    impl Exec for RowStack {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            match (prog, args.first().map(String::as_str)) {
                ("spira-lc", Some("show")) => Out::ok(self.0),
                _ => Out::ok(""),
            }
        }
    }

    const ADOPTED_ROW: &str =
        r#"{"bead":{"state":"WORKING","stack":"{\"sp-b\": \"tipB\"}","stack_depth":"1"}}"#;

    #[test_id(tnfkyyh)]
    #[test]
    fn a_stack_adopted_mid_session_is_what_the_brief_names_though_the_claim_had_none() {
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let lead = with_run_over(
            vars,
            &NoBd,
            Dirty(vec![]),
            &RowStack(ADOPTED_ROW),
            &|| 0,
            &Seams(Default::default()),
            "",
            |r| {
                assert!(r.s.stack.is_empty(), "the claim carried no stack");
                r.lead_briefs(Path::new("w/own"), "head", &[])
            },
        );
        assert!(
            lead.contains("## Stacked on unlanded work") && lead.contains("- sp-b at tipB"),
            "{lead}"
        );
    }

    #[derive(Clone, Default)]
    struct MergeGit(Arc<Mutex<Vec<Vec<String>>>>);
    impl Git for MergeGit {
        fn git(&self, _: &Path, args: &[&str]) -> Out {
            self.0
                .lock()
                .unwrap()
                .push(args.iter().map(|a| a.to_string()).collect());
            match args
                .iter()
                .find(|a| matches!(**a, "merge-tree" | "commit-tree"))
            {
                Some(&"merge-tree") => Out::ok("treeoid\n"),
                Some(_) => Out::ok("adopted-base\n"),
                None => Out::ok(""),
            }
        }
    }

    #[test_id(t8g5ba1)]
    #[test]
    fn the_ahead_of_base_reads_count_from_the_landing_ref_merged_with_an_adopted_stack() {
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let git = MergeGit::default();
        let adopted: BTreeMap<String, String> = [("sp-b".to_string(), "tipB".to_string())].into();
        let (claimed, adopted_base) = with_run_launching(
            vars,
            &NoBd,
            git.clone(),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &NoLaunch,
            "",
            |r| {
                r.s.base = "local/main".into();
                r.s.base_fq = "local/main".into();
                (r.base_fq_for(&r.s.stack.clone()), r.base_fq_for(&adopted))
            },
        );
        assert_eq!(
            (claimed.as_str(), adopted_base.as_str()),
            ("local/main", "adopted-base")
        );
        let calls = git.0.lock().unwrap();
        assert!(
            calls
                .iter()
                .any(|c| c.contains(&"merge-tree".to_string()) && c.contains(&"tipB".to_string())),
            "{calls:?}"
        );
    }

    #[test_id(tgiaz4m)]
    #[test]
    fn an_adopted_stack_that_will_not_merge_is_said_aloud_and_reads_against_the_claims_base() {
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let sink = Mute::default();
        let adopted: BTreeMap<String, String> = [("sp-b".to_string(), "tipB".to_string())].into();
        let base = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            &NoLaunch,
            "",
            |r| {
                r.s.base = "local/main".into();
                r.s.base_fq = "claim-base".into();
                r.base_fq_for(&adopted)
            },
        );
        assert_eq!(base, "claim-base");
    }

    /// What the session port was launched with, and what its scratch held at that moment.
    struct ScratchAtLaunch {
        dir: PathBuf,
        seen: Mutex<Vec<(Vec<String>, Option<usize>)>>,
    }
    impl Launcher for ScratchAtLaunch {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            let held = std::fs::read_dir(&self.dir).ok().map(|d| d.count());
            self.seen.lock().unwrap().push((spec.args.clone(), held));
            0
        }
    }

    /// The `--settings` the session port is launched with under a heimdall threshold of `still`.
    fn settings_launched_under(still: Option<&str>) -> serde_json::Value {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-bounds-launch");
        let w = work.path().to_path_buf();
        std::fs::create_dir_all(w.join("bin")).unwrap();
        testkit::write_exe(w.join("bin/dwarf"), "#!/bin/sh\n");
        let port = ScratchAtLaunch {
            dir: w.join("none"),
            seen: Default::default(),
        };
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        if let Some(still) = still {
            vars.insert("SPIRA_HEIMDALL_STILL_SECS".into(), still.into());
        }
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &port,
            "",
            |r| {
                r.s.logf = Some(w.join("log"));
                r.s.bead = "sp-x".into();
                r.s.model_override = Some("m".into());
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = w.join("run");
                r.conf.home = w.join("spira");
                let ran = r.session(&w).map_err(|a| format!("{a:?}"));
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
                ran
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let seen = port.seen.lock().unwrap();
        let args = &seen[0].0;
        let at = args.iter().position(|a| a == "--settings").unwrap();
        serde_json::from_str(&args[at + 1]).unwrap()
    }

    #[test_id(tqablyv)]
    #[test]
    fn a_session_on_a_registered_executor_is_given_no_shell_prefix() {
        let work = testkit::TempDir::new("dwarf-bounds-executor");
        let w = work.path().to_path_buf();
        std::fs::create_dir_all(w.join("bin")).unwrap();
        testkit::write_exe(w.join("bin/dwarf"), "#!/bin/sh\n");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let settings = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &Launched(Default::default()),
            "",
            |r| {
                r.s.model_override = Some("m".into());
                r.conf.run = w.join("run");
                r.conf.home = w.join("spira");
                let mut settings = |executor| {
                    r.s.executor = executor;
                    let args = r.claude_argv(&w.join("sys")).unwrap();
                    let at = args.iter().position(|a| a == "--settings").unwrap();
                    args[at + 1].clone()
                };
                let local = settings(None);
                let remote = settings(Some(crate::executor::Registered {
                    name: "r".into(),
                    argv: vec!["adapter".into()],
                    cuts: Default::default(),
                }));
                (local, remote)
            },
        );
        assert!(
            settings.0.contains("CLAUDE_CODE_SHELL_PREFIX"),
            "{}",
            settings.0
        );
        assert!(
            !settings.1.contains("CLAUDE_CODE_SHELL_PREFIX"),
            "{}",
            settings.1
        );
    }

    #[test_id(tct2e7x)]
    #[test]
    fn a_launched_session_is_given_a_silence_bound_below_the_configured_alarm() {
        for (site, still) in [(None, 900), (Some("600"), 600)] {
            let settings = settings_launched_under(site);
            let prefix = settings["env"]["CLAUDE_CODE_SHELL_PREFIX"]
                .as_str()
                .unwrap_or_else(|| panic!("no shell prefix: {settings}"));
            let (program, ms) = prefix.split_once(" --bound-run ").unwrap();
            assert!(Path::new(program).ends_with("bin/dwarf"), "{prefix}");
            assert_eq!(ms.parse::<u64>().unwrap(), still * 400, "{site:?}");
        }
    }

    #[test_id(tdocdsy)]
    #[test]
    fn an_enforced_session_is_launched_on_an_empty_scratch_it_may_write_and_teardown_removes_it() {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-scratch");
        let w = work.path().to_path_buf();
        let dir = Run::session_scratch(&w.join("run"), "sp-x");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("draft-1.md"), "an earlier session's").unwrap();
        let port = ScratchAtLaunch {
            dir: dir.clone(),
            seen: Default::default(),
        };
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &port,
            "",
            |r| {
                r.s.logf = Some(w.join("log"));
                r.s.bead = "sp-x".into();
                r.s.model_override = Some("m".into());
                r.rune.enforced = true;
                r.rune.tools = "Edit(/{{SCRATCH}}/**)".into();
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = w.join("run");
                let ran = r.session(&w).map_err(|a| format!("{a:?}"));
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
                ran
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let seen = port.seen.lock().unwrap();
        let (args, held) = &seen[0];
        assert_eq!(*held, Some(0), "the scratch at launch");
        let rule = format!("Edit(/{}/**)", dir.display());
        assert!(args.contains(&rule), "{rule}: {args:?}");
        assert!(!dir.exists(), "teardown left {}", dir.display());
    }

    #[test_id(tav6yvb)]
    #[test]
    fn the_env_the_session_port_receives_carries_the_worktree_tmpdir() {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-tmpdir-spec");
        let w = work.path().to_path_buf();
        let cap = Capture(Default::default());
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &cap,
            "",
            |r| {
                r.s.logf = Some(w.join("log"));
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                let work_bin = bin.join("work");
                testkit::write_exe(&work_bin, "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = w.join("run");
                r.session(&w).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let envs = cap.0.lock().unwrap();
        let want = Run::session_tmpdir(work.path()).display().to_string();
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].get("TMPDIR"), Some(&want));
    }

    struct OneStatute;
    impl Bd for OneStatute {
        fn bd(&self, _: &[String]) -> Out {
            Out::ok(r#"{"law-b":"B text"}"#)
        }
    }

    fn statutes_with_release(release: Option<&str>) -> Result<String, String> {
        statutes_of(release, false)
    }

    fn statutes_of(release: Option<&str>, enforced: bool) -> Result<String, String> {
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "r/0123abc".into());
        for k in [
            "SPIRA_MEMORIES_CACHE",
            "SPIRA_STATUTE_CORE",
            "SPIRA_STATUTE_CORE_LOCAL",
        ] {
            vars.insert(k.into(), String::new());
        }
        match release {
            Some(r) => vars.insert(spira_config::RELEASE_ENV.into(), r.into()),
            None => vars.remove(spira_config::RELEASE_ENV),
        };
        with_run_over(
            vars,
            &OneStatute,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            "",
            |r| {
                r.rune.enforced = enforced;
                r.statutes()
            },
        )
    }

    #[test_id(thv5txh)]
    #[test]
    fn an_enforced_runes_statute_index_names_a_command_its_list_admits() {
        let brief = statutes_of(Some("r/current"), true).unwrap();
        assert!(
            brief.contains("    work law <slug-without-law-prefix>") && !brief.contains("rule.sh"),
            "{brief}"
        );
    }

    #[test_id(tyupble)]
    #[test]
    fn a_dwarfs_statute_index_names_rule_sh_through_the_declared_release_not_its_checkout() {
        let brief = statutes_with_release(Some("r/current")).unwrap();
        assert!(
            brief.contains("r/current/rule.sh show <slug-without-law-prefix>"),
            "{brief}"
        );
        assert!(
            !brief.contains("r/0123abc") && !brief.contains("<harness>"),
            "{brief}"
        );
    }

    #[test_id(toqpyxi)]
    #[test]
    fn a_dwarf_with_an_unset_or_empty_release_refuses_to_render_its_statutes() {
        for release in [None, Some("")] {
            let e = statutes_with_release(release).unwrap_err();
            assert!(e.contains("SPIRA_RELEASE is not set"), "{release:?}: {e}");
        }
    }

    fn gate_reservation_after_release(submitted: Option<i64>) -> Option<String> {
        let work = testkit::TempDir::new("dwarf-reserve");
        let base = work.path().join("builds");
        with_run(&NoBd, &Seams(Default::default()), Dirty(vec![]), "", |r| {
            r.s.bead = "sp-res".into();
            r.s.submitted_at = submitted;
            r.s.build_dir = Some(
                spira_config::build_dir::lease_for(
                    std::slice::from_ref(&base),
                    "sp-res",
                    "spira",
                    1,
                    spira_config::build_dir::HolderKind::Hand,
                )
                .unwrap(),
            );
            r.release_build_dir();
        });
        std::fs::read_to_string(base.join("spira/1.gate")).ok()
    }

    #[test_id(tplace4)]
    #[test]
    fn a_submitted_run_reserves_its_build_directory_for_its_gate_and_an_unsubmitted_one_does_not() {
        assert_eq!(
            gate_reservation_after_release(Some(T0)).as_deref(),
            Some("sp-res")
        );
        assert_eq!(gate_reservation_after_release(None), None);
    }

    #[test_id(tmyzyip)]
    #[test]
    fn a_submitted_runs_teardown_gives_its_build_directory_to_the_gate_before_it_returns() {
        struct Submitted;
        impl Exec for Submitted {
            fn exec(
                &self,
                prog: &str,
                args: &[String],
                _: Option<Vec<u8>>,
                _: Option<&Path>,
            ) -> Out {
                if prog == "spira-lc" && args.first().map(String::as_str) == Some("show") {
                    return Out::ok(format!(
                        r#"{{"bead":{{"bead_id":"{}","state":"SUBMITTED","since":{T0}}}}}"#,
                        args[1]
                    ));
                }
                Out::ok("")
            }
        }
        let work = testkit::TempDir::new("dwarf-teardown-release");
        let base = work.path().join("builds");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        with_run_over(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Submitted,
            &|| T0,
            &Seams(Default::default()),
            "",
            |r| {
                r.s.bead = "sp-res".into();
                r.s.claimed_at = Some(T0);
                r.s.build_dir = Some(
                    spira_config::build_dir::lease_for(
                        std::slice::from_ref(&base),
                        "sp-res",
                        "spira",
                        1,
                        spira_config::build_dir::HolderKind::Hand,
                    )
                    .unwrap(),
                );
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
                assert!(r.s.build_dir.is_none(), "teardown still holds the lease");
            },
        );
        assert_eq!(
            std::fs::read_to_string(base.join("spira/1.gate"))
                .ok()
                .as_deref(),
            Some("sp-res")
        );
    }

    #[test_id(tidh7a3)]
    #[test]
    fn a_sweep_during_the_fast_tier_deletes_nothing_in_the_sessions_build_folder() {
        use spira_config::build_dir as bd;
        let dir = testkit::TempDir::new("dwarf-fast-tier-sweep");
        let base = dir.path().join("builds");
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join("spira")).unwrap();
        std::fs::write(work.join("spira/build-fence.sh"), "").unwrap();
        let lease = bd::lease_for(
            std::slice::from_ref(&base),
            "sp-a",
            "spira",
            1,
            bd::HolderKind::Hand,
        )
        .unwrap();
        // An output no fingerprint names: a trim removes it at any age.
        let orphan = lease.dir().join("debug/deps/libx-00000000000000bb.rlib");
        for f in [
            orphan.clone(),
            lease
                .dir()
                .join("debug/.fingerprint/y-00000000000000aa/lib-y"),
        ] {
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, "built").unwrap();
        }
        let sweep = || {
            let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), "spira".to_string())]);
            let registry =
                spira_config::repos::Registry::new(Some("spira|x\n"), &env, Path::new("x"));
            let limits = bd::pool::Limits {
                budget_bytes: 1 << 30,
                floor_pct: 10,
                registry: &registry,
            };
            bd::pool::sweep(
                std::slice::from_ref(&base),
                &limits,
                &|| false,
                std::time::SystemTime::now(),
                &|_| {
                    Some(bd::pool::Disk {
                        used: 0,
                        free: 100,
                        total: 100,
                    })
                },
                &|_| 10,
            );
        };
        struct Sweeping<'a> {
            sweep: &'a (dyn Fn() + Sync),
            orphan: PathBuf,
            kept: Mutex<Vec<bool>>,
        }
        impl Exec for Sweeping<'_> {
            fn exec(
                &self,
                prog: &str,
                args: &[String],
                _: Option<Vec<u8>>,
                _: Option<&Path>,
            ) -> Out {
                if prog == "spira-lc" && args[0] == "show" {
                    return Out::ok(format!(
                        r#"{{"bead":{{"bead_id":"{}","state":"SUBMITTED","since":{T0}}}}}"#,
                        args[1]
                    ));
                }
                if args.iter().any(|a| a == "spira/build-fence.sh") {
                    (self.sweep)();
                    self.kept.lock().unwrap().push(self.orphan.exists());
                }
                Out::ok("")
            }
        }
        let exec = Sweeping {
            sweep: &sweep,
            orphan: orphan.clone(),
            kept: Default::default(),
        };
        let mut vars = crate::tests::complete_vars();
        vars.insert(
            "SPIRA_RUN".into(),
            dir.path().join("run").display().to_string(),
        );
        let (seam, notes) = (Seams(Default::default()), Notes(Default::default()));
        {
            let _cwd_owner = OTEL.lock().unwrap_or_else(|e| e.into_inner());
            let cwd = std::env::current_dir().unwrap();
            with_run_launching(
                vars,
                &notes,
                CleanGit,
                &exec,
                &|| 0,
                &seam,
                &Mute::default(),
                &NoLaunch,
                "",
                |r| {
                    r.s.bead = "sp-a".into();
                    r.s.work = Some(work.clone());
                    r.s.repo = work.clone();
                    r.s.build_dir = Some(lease);
                    r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                    r.teardown(0);
                    assert!(r.s.build_dir.is_none(), "teardown still holds the lease");
                },
            );
            std::env::set_current_dir(cwd).unwrap();
        }
        assert_eq!(*exec.kept.lock().unwrap(), [true]);
        // The same pass trims it once the folder is released and the gate's reservation is gone.
        let gate = base.join("spira/1.gate");
        assert_eq!(std::fs::read_to_string(&gate).unwrap(), "sp-a");
        std::fs::remove_file(gate).unwrap();
        sweep();
        assert!(!orphan.exists(), "the sweep had nothing it could remove");
    }

    #[test_id(tqumq7u)]
    #[test]
    fn a_reservation_that_cannot_be_written_is_logged_with_its_path_and_bead() {
        let work = testkit::TempDir::new("dwarf-reserve-fail");
        let base = work.path().join("builds");
        std::fs::create_dir_all(base.join("spira/1.gate")).unwrap();
        let sink = Mute::default();
        with_run_sink(
            crate::tests::complete_vars(),
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.s.bead = "sp-res".into();
                r.s.submitted_at = Some(T0);
                r.s.build_dir = Some(
                    spira_config::build_dir::lease_for(
                        std::slice::from_ref(&base),
                        "sp-res",
                        "spira",
                        1,
                        spira_config::build_dir::HolderKind::Hand,
                    )
                    .unwrap(),
                );
                r.release_build_dir();
            },
        );
        let lines = sink.0.lock().unwrap();
        let gate = base.join("spira/1.gate").display().to_string();
        assert!(
            lines.iter().any(|l| l.contains("could not reserve")
                && l.contains(&gate)
                && l.contains("sp-res")),
            "{lines:?}"
        );
    }

    #[test_id(ttez6v8)]
    #[test]
    fn a_released_build_directory_logs_one_lease_report_naming_the_bead() {
        let work = testkit::TempDir::new("dwarf-lease-report");
        let base = work.path().join("builds");
        let sink = Mute::default();
        with_run_sink(
            crate::tests::complete_vars(),
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.s.bead = "sp-res".into();
                r.s.build_dir = Some(
                    spira_config::build_dir::lease_for(
                        std::slice::from_ref(&base),
                        "sp-res",
                        "spira",
                        1,
                        spira_config::build_dir::HolderKind::Hand,
                    )
                    .unwrap(),
                );
                r.release_build_dir();
                r.release_build_dir();
            },
        );
        let lines = sink.0.lock().unwrap();
        let reports: Vec<&String> = lines
            .iter()
            .filter(|l| l.contains("build folder "))
            .collect();
        let want = format!(
            "build folder {} repo:spira item:sp-res state:new first_build_secs:none",
            base.join("spira/1").display()
        );
        assert!(
            reports.len() == 1 && reports[0].ends_with(&want),
            "{lines:?}"
        );
    }

    /// A day whose newest lease is in the far future and held one folder: the next release cuts to one.
    const ONE_FOLDER_IS_NORMAL: &str =
        r#"{"version":1,"peaks":[{"at":"2999-01-01T00:00:00.000000000Z","live":1}]}"#;

    #[test_id(t5i8uy8)]
    #[test]
    fn a_runs_release_deletes_nothing_and_leaves_the_folder_marked_for_the_pools_service() {
        let work = testkit::TempDir::new("dwarf-surplus");
        let base = work.path().join("builds");
        let bases = std::slice::from_ref(&base);
        let two = ["a", "b"].map(|w| {
            spira_config::build_dir::lease_for(
                bases,
                w,
                "spira",
                2,
                spira_config::build_dir::HolderKind::Hand,
            )
            .unwrap()
        });
        two.into_iter().for_each(|l| {
            l.release();
        });
        let sink = Mute::default();
        with_run_sink(
            crate::tests::complete_vars(),
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            "",
            |r| {
                r.s.build_dir = Some(
                    spira_config::build_dir::lease_for(
                        bases,
                        "sp-s",
                        "spira",
                        2,
                        spira_config::build_dir::HolderKind::Hand,
                    )
                    .unwrap(),
                );
                std::fs::write(base.join("spira/peaks.json"), ONE_FOLDER_IS_NORMAL).unwrap();
                r.release_build_dir();
            },
        );
        assert_eq!(
            ["spira/1", "spira/2"]
                .iter()
                .filter(|d| base.join(d).exists())
                .count(),
            2
        );
        assert_eq!(
            std::fs::read_dir(base.join(".released")).unwrap().count(),
            2
        );
    }

    /// A session of the shipped mender rune beside one idle warm folder of its repository, with
    /// `others` more folders leased under a ceiling of 1: the log, and the target it built in.
    fn mender_session(others: usize) -> (Vec<String>, Option<String>) {
        use spira_config::build_dir as bd;
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-mender-lease");
        let w = work.path().to_path_buf();
        let base = w.join("builds");
        let lease = |who: &str| {
            let bases = std::slice::from_ref(&base);
            bd::lease_for(bases, who, "spira", 9, bd::HolderKind::Hand).unwrap()
        };
        let held: Vec<_> = (0..others).map(|_| lease("sp-held")).collect();
        let previous = lease("sp-prev");
        std::fs::write(previous.dir().join(".rustc_info.json"), "{}").unwrap();
        previous.release();
        let toml =
            spira_config::process::fixture_toml(&w, &[("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "1")]);
        let shipped = testkit::manifest_dir().join("../spira");
        let rune_vars: BTreeMap<String, String> = ["RUNE_BUILDS", "RUNE_REACTIVE"]
            .iter()
            .map(|k| {
                let v = spira_config::runes::rune_get(&shipped, "mender", k, "");
                (k.to_string(), v)
            })
            .collect();
        let cap = Capture(Default::default());
        let sink = Mute::default();
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_TOML".into(), toml.display().to_string());
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_RUN".into(), "run/spira".into());
        vars.insert("SPIRA_DWARF_BUILD_BASE".into(), base.display().to_string());
        crate::tests::publish_shares(&base);
        vars.insert("SPIRA_DWARF_BUILD_BUDGET_GIB".into(), "60".into());
        let _env = testkit::env(&[(
            spira_config::process::TOML_ENV,
            Some(toml.to_str().unwrap()),
        )]);
        let cwd = std::env::current_dir().unwrap();
        let res = spira_config::process::with_fresh(|| {
            with_run_launching(
                vars,
                &NoBd,
                Dirty(vec![]),
                &Lc,
                &|| 0,
                &Seams(Default::default()),
                &sink,
                &cap,
                "",
                |r| {
                    r.rune = Rune::from_vars("mender", &rune_vars);
                    r.s.logf = Some(w.join("log"));
                    r.s.repo_name = "spira".into();
                    let bin = w.join("model-bin");
                    std::fs::create_dir_all(&bin).unwrap();
                    testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                    r.d.env.set(
                        spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                        &bin.display().to_string(),
                    );
                    r.session(&w).map_err(|a| format!("{a:?}"))
                },
            )
        })
        .unwrap();
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        drop(held);
        let target = cap.0.lock().unwrap()[0].get("CARGO_TARGET_DIR").cloned();
        let lines = sink.0.lock().unwrap().clone();
        let target = target.map(|t| t.replace(&format!("{}/", base.display()), ""));
        (lines, target)
    }

    #[test_id(thzirk0)]
    #[test]
    fn a_mender_session_takes_the_repositorys_idle_warm_build_directory() {
        let (lines, target) = mender_session(0);
        assert!(
            lines
                .iter()
                .any(|l| l.contains("build directory ") && l.ends_with("— warm")),
            "{lines:?}"
        );
        assert_eq!(target.as_deref(), Some("spira/1"), "{lines:?}");
    }

    #[test_id(t99rlmx)]
    #[test]
    fn a_mender_is_never_refused_a_build_directory_by_the_ceiling() {
        let (lines, target) = mender_session(1);
        assert_eq!(target.as_deref(), Some("spira/2"), "{lines:?}");
    }

    fn session_env_of(builds: bool) -> BTreeMap<String, String> {
        session_launch(builds, &[], Some("run/spira")).unwrap()
    }

    fn session_launch(
        builds: bool,
        declared: &[&str],
        run_root: Option<&str>,
    ) -> Result<BTreeMap<String, String>, String> {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-cargo-env");
        let w = work.path().to_path_buf();
        let cap = Capture(Default::default());
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        match run_root {
            Some(r) => vars.insert("SPIRA_RUN".into(), r.into()),
            None => vars.remove("SPIRA_RUN"),
        };
        vars.insert("CARGO_INCREMENTAL".into(), "0".into());
        vars.insert("CARGO_BUILD_INCREMENTAL".into(), "false".into());
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &cap,
            "",
            |r| {
                r.s.logf = Some(w.join("log"));
                r.rune.builds = builds;
                if !declared.is_empty() {
                    r.rune.name = "mender".into();
                }
                r.rune.env = declared.iter().map(|k| k.to_string()).collect();
                r.conf.v.insert(
                    spira_config::build_dir::BASE_ENV.into(),
                    w.join("builds").display().to_string(),
                );
                if builds {
                    spira_config::shares::publish(
                        &w.join("builds"),
                        &spira_config::shares::Shares { jobs: 6, tests: 3 },
                    )
                    .unwrap();
                    r.s.build_dir = Some(
                        spira_config::build_dir::lease_for(
                            &[w.join("builds")],
                            "sp-x",
                            "spira",
                            1,
                            spira_config::build_dir::HolderKind::Hand,
                        )
                        .unwrap(),
                    );
                }
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.session(&w).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res?;
        let envs = cap.0.lock().unwrap();
        assert_eq!(envs.len(), 1);
        Ok(envs[0].clone())
    }

    #[test_id(tq5h8cz)]
    #[test]
    fn a_mender_launch_without_the_run_root_is_refused_before_the_model_starts_and_charges_no_attempt(
    ) {
        let err = session_launch(false, &["SPIRA_RUN"], None).unwrap_err();
        assert!(
            err.contains("Harness") && err.contains("SPIRA_RUN") && err.contains("mender"),
            "{err}"
        );
    }

    #[test_id(tr9d3ka)]
    #[test]
    fn a_mender_launch_carries_the_run_root_it_declares_and_a_builder_launch_does_not() {
        let mender = session_launch(false, &["SPIRA_RUN"], Some("run/spira")).unwrap();
        assert_eq!(
            mender.get("SPIRA_RUN").map(String::as_str),
            Some("run/spira")
        );
        let builder = session_launch(false, &[], Some("run/spira")).unwrap();
        assert!(
            !builder.contains_key("SPIRA_RUN") && !builder.contains_key("SPIRA_PROD"),
            "{builder:?}"
        );
    }

    #[test_id(tjjyb9n)]
    #[test]
    fn a_building_session_compiles_under_the_harness_jobs_and_threads_and_never_one_shot() {
        let env = session_env_of(true);
        assert_eq!(env.get("CARGO_BUILD_JOBS").map(String::as_str), Some("6"));
        assert_eq!(env.get("RUST_TEST_THREADS").map(String::as_str), Some("4"));
        assert_eq!(
            env.get("TESTENV_SUITES_AT_ONCE").map(String::as_str),
            Some("3")
        );
        let build = env.get("CARGO_TARGET_DIR").expect("a leased directory");
        let bases = env.get("SCCACHE_BASEDIRS").expect("base folders");
        assert!(
            bases.split(':').any(|d| d == build),
            "{bases} lacks {build}"
        );
        assert!(
            !env.contains_key("CARGO_INCREMENTAL") && !env.contains_key("CARGO_BUILD_INCREMENTAL"),
            "{env:?}"
        );
    }

    #[test_id(t96x90m)]
    #[test]
    fn a_session_that_does_not_build_gets_no_jobs_or_threads() {
        let env = session_env_of(false);
        assert!(
            !env.contains_key("CARGO_BUILD_JOBS") && !env.contains_key("RUST_TEST_THREADS"),
            "{env:?}"
        );
    }

    const USAGE_OK: &str = r#"usage_command = ["sh", "-c", "echo '{\"five_hour\":{\"utilization\":0.1,\"resets_at\":4102444800}}'"]
"#;

    /// What the box's usage call would have kept for every tool sign-in `rune` lists.
    fn kept_usage(run: &Path, rune: &str, spec: &str, now: i64) {
        let answer = r#"{"five_hour":{"utilization":0.1,"resets_at":4102444800}}"#;
        for e in crate::conf::persona_sign_ins(rune, spec).unwrap() {
            let src = spira_config::tool_usage::Source {
                key: spira_config::tool_usage::key(&e),
                window_secs: 60,
                ..Default::default()
            };
            spira_config::tool_usage::refresh_with(run, &src, now, || Ok(answer.to_string()));
        }
    }

    fn signed_in_dir(root: &Path) -> PathBuf {
        let dir = root.join("accounts/builder");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".credentials.json"),
            r#"{"claudeAiOauth":{"refreshToken":"fixture-refresh","subscriptionType":"max"}}"#,
        )
        .unwrap();
        dir
    }

    /// The complete fixture with `over` layered on top, as `$SPIRA_TOML`.
    fn spec_over(root: &Path, over: &str) -> String {
        let over_file = root.join("over.toml");
        std::fs::write(&over_file, over).unwrap();
        format!(
            "{}:{}",
            super::complete_vars()["SPIRA_TOML"],
            over_file.display()
        )
    }

    fn builder_names(dir: Option<&Path>) -> String {
        let key = dir
            .map(|d| format!("sign_ins = \"claude:{}\"\n", d.display()))
            .unwrap_or_default();
        format!(
            "[persona.builder]\nmodel = \"claude-x\"\n{key}[persona.mender]\nmodel = \"claude-x\"\n"
        )
    }

    /// The env `Run::session` hands the launcher for `rune` under `over`, with `exported` set in
    /// the dwarf's own environment.
    fn session_env_signed(
        root: &Path,
        rune: &str,
        over: &str,
        exported: Option<&str>,
    ) -> BTreeMap<String, String> {
        session_env_declaring(root, rune, over, exported, &Default::default())
    }
    fn session_env_declaring(
        root: &Path,
        rune: &str,
        over: &str,
        exported: Option<&str>,
        declared: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let cap = Capture(Default::default());
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_TOML".into(), spec_over(root, over));
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &cap,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                r.rune = Rune::from_vars(rune, declared);
                if let Some(e) = exported {
                    r.d.env.set("CLAUDE_CONFIG_DIR", e);
                }
                r.resolve_sign_in()?;
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = root.join("run");
                r.session(root).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let envs = cap.0.lock().unwrap();
        assert_eq!(envs.len(), 1);
        envs[0].clone()
    }

    #[test_id(toh56uc)]
    #[test]
    fn a_registered_executor_that_cannot_prepare_ends_the_session_as_a_harness_failure_and_local_never_launches(
    ) {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let root = testkit::TempDir::new("dwarf-executor-fails");
        let adapter = root.join("adapter");
        testkit::write_exe(
            &adapter,
            "#!/bin/sh\necho \"no worker is free\" >&2\nexit 9\n",
        );
        let over = format!(
            "[executor.far]\ncommand = [\"{}\"]\n[persona.builder]\nmodel = \"claude-x\"\nexecutor = \"far\"\n",
            adapter.display()
        );
        let cap = Capture(Default::default());
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_TOML".into(), spec_over(root.path(), &over));
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &cap,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                r.rune = Rune::from_vars("builder", &Default::default());
                r.s.executor =
                    crate::executor::resolve("builder", &r.conf.s(spira_config::process::TOML_ENV))
                        .unwrap();
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = root.join("run");
                r.session(root.path())
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        match res {
            Err(crate::run::Abort::Harness(m)) => {
                assert!(m.contains("no worker is free") && m.contains("far"), "{m}")
            }
            other => panic!("{other:?}"),
        }
        assert!(cap.0.lock().unwrap().is_empty(), "nothing started on local");
    }

    struct BoxNotSetUp;
    impl Launcher for BoxNotSetUp {
        fn run(&self, _: &SessionSpec, stop: &Stop) -> i32 {
            stop.fail_executor("the box could not be set up: the second user (uid 1000)");
            crate::boxed::NOT_SET_UP
        }
    }

    #[test_id(tz6zotc)]
    #[test]
    fn a_box_that_cannot_be_set_up_ends_the_session_as_a_harness_failure_which_charges_no_attempt()
    {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let root = testkit::TempDir::new("dwarf-box-fails");
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert(
            "SPIRA_TOML".into(),
            spec_over(root.path(), "[persona.builder]\nmodel = \"claude-x\"\n"),
        );
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &BoxNotSetUp,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                r.rune = Rune::from_vars("builder", &Default::default());
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = root.join("run");
                r.session(root.path())
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        assert!(
            matches!(&res, Err(crate::run::Abort::Harness(m)) if m.contains("the second user")),
            "{res:?}"
        );
    }

    #[test_id(twlsmsg)]
    #[test]
    fn a_builder_session_signs_in_from_its_runes_configured_directory_and_mender_does_not() {
        let root = testkit::TempDir::new("dwarf-signin");
        let dir = signed_in_dir(root.path());
        let over = builder_names(Some(&dir));
        let builder = session_env_signed(root.path(), "builder", &over, None);
        assert_eq!(
            builder.get("CLAUDE_CONFIG_DIR"),
            Some(&dir.display().to_string())
        );
        let mender = session_env_signed(root.path(), "mender", &over, None);
        assert!(!mender.contains_key("CLAUDE_CONFIG_DIR"), "{mender:?}");
    }

    struct Specs(Mutex<Vec<SessionSpec>>, i32);
    impl Launcher for Specs {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            self.0.lock().unwrap().push(spec.clone());
            self.1
        }
    }

    /// `Run::session` for a builder whose persona names a tool, whose launch exits `rc`.
    fn tool_session(root: &Path, rc: i32) -> (Result<(), String>, Vec<SessionSpec>) {
        let launched = Specs(Default::default(), rc);
        let res = tool_run(root, &launched, &NoBd, &Lc, |_r, done| {
            done.map_err(|a| format!("{a:?}"))
        });
        let seen = launched.0.lock().unwrap().clone();
        (res, seen)
    }

    /// [`tool_session`] on `launched`, handing how the session ended to `then`.
    fn tool_run<T>(
        root: &Path,
        launched: &dyn Launcher,
        bd: &dyn Bd,
        exec: &dyn Exec,
        then: impl FnOnce(&mut Run, Result<(), Abort>) -> Result<T, String>,
    ) -> Result<T, String> {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let release = root.join("release");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        for name in ["saga-adapter", "dwarf"] {
            testkit::write_exe(release.join("bin").join(name), "#!/bin/sh\n");
        }
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_RAPID_RECUR_THRESHOLD".into(), "2".into());
        let home = root.join("a-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("auth"), "x").unwrap();
        let over = format!(
            "[tool.a]\ncommand = [\"~/a\", \"acp\"]\n{USAGE_OK}ask_mode = \"ask\"\naddresses = [\"h.example:443\"]\n\
             [persona.builder]\nmodel = \"m\"\nsign_ins = \"a:{}\"\n",
            home.display()
        );
        vars.insert("SPIRA_TOML".into(), spec_over(root, &over));
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            bd,
            Dirty(vec![]),
            exec,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            launched,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                r.rune = Rune::from_vars("builder", &Default::default());
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.d.env
                    .set(spira_config::RELEASE_ENV, &release.display().to_string());
                r.conf.run = root.join("run");
                std::fs::create_dir_all(&r.conf.run).unwrap();
                for (file, text) in [("system", "Be a builder.\n"), ("task", "Do it.\n")] {
                    let name = format!("{}.{file}.md", r.s.bead);
                    std::fs::write(r.conf.run.join(name), text).unwrap();
                }
                kept_usage(&r.conf.run, "builder", &r.conf.s("SPIRA_TOML"), 0);
                r.resolve_sign_in()?;
                let done = r.session(root);
                then(r, done)
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res
    }

    // covers: UC-safety-fences-39
    #[test_id(tacpd01)]
    #[test]
    fn a_persona_on_a_tool_runs_it_in_the_box_behind_the_shipped_adapter() {
        let root = testkit::TempDir::new("dwarf-tool");
        let (res, seen) = tool_session(root.path(), 0);
        res.unwrap();
        let spec = &seen[0];
        assert_eq!(spec.prog, format!("{}/a", system_paths::boxed::SIGNIN));
        assert_eq!(spec.args, ["acp"]);
        let task = std::fs::read_to_string(&spec.stdin_file).unwrap();
        assert_eq!(task, "Be a builder.\nDo it.\n");
        let bx = spec.boxed.as_ref().expect("a box");
        assert_eq!(
            bx.tool.signin,
            root.path().join("a-home").display().to_string()
        );
        assert!(
            bx.outer[0].ends_with("release/bin/saga-adapter"),
            "{:?}",
            bx.outer
        );
        assert_eq!(&bx.outer[1..3], ["acp", "--cwd"]);
        assert!(bx.outer.iter().any(|a| a == "--saga"));
    }

    // covers: UC-safety-fences-39
    #[test_id(tacpd02)]
    #[test]
    fn a_tool_that_failed_ends_the_session_as_a_harness_failure_which_charges_no_attempt() {
        let root = testkit::TempDir::new("dwarf-tool-failed");
        let (res, _) = tool_session(root.path(), i32::from(saga_acp::HARNESS_EXIT));
        let said = res.unwrap_err();
        assert!(
            said.starts_with("Harness") && said.contains("stopped answering"),
            "{said}"
        );
    }

    /// An adapter whose session opened (when `session` is `Some`) and then ended for `why`.
    struct Broke {
        session: Option<&'static str>,
        why: &'static str,
    }
    impl Launcher for Broke {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            let opened = saga::Body::SessionOpened {
                version: saga::VERSION,
                tool: "a".into(),
                model: saga::Told::Not,
                session: self
                    .session
                    .map_or(saga::Told::Not, |s| saga::Told::Full(s.into())),
                declares: Default::default(),
            };
            let ended = saga::Body::TurnEnded {
                outcome: saga::Outcome::Failed,
                why: saga::Why::Error,
                label: saga::Told::Not,
                detail: saga::Told::Full(self.why.into()),
                spent: None,
            };
            let lines: String = [opened, ended]
                .map(|body| saga::Entry::new(0, body).line())
                .concat();
            let mut saga = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(saga::saga_path(&spec.log))
                .unwrap();
            std::io::Write::write_all(&mut saga, lines.as_bytes()).unwrap();
            i32::from(saga_acp::HARNESS_EXIT)
        }
    }

    struct LcLog(Mutex<Vec<(String, Vec<String>, String)>>);
    impl Exec for LcLog {
        fn exec(
            &self,
            prog: &str,
            args: &[String],
            stdin: Option<Vec<u8>>,
            dir: Option<&Path>,
        ) -> Out {
            self.0.lock().unwrap().push((
                prog.into(),
                args.to_vec(),
                String::from_utf8_lossy(&stdin.unwrap_or_default()).into_owned(),
            ));
            Lc.exec(prog, args, None, dir)
        }
    }

    // covers: UC-safety-fences-39
    #[test_id(tsp0o03)]
    #[test]
    fn a_session_that_had_started_is_noted_as_ended_for_the_adapters_reason() {
        const WHY: &str = "the tool ran call c1 without its hook asking the fences";
        let run_once = |root: &Path, broke: &Broke, bd: &Notes, exec: &LcLog| {
            tool_run(root, broke, bd, exec, |r, done| {
                r.ledger = Ledger {
                    path: r.conf.ledger(),
                    dry: false,
                };
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                let rc = r.work_ended(done);
                r.teardown(rc);
                Ok(())
            })
            .unwrap();
        };
        let harness_notes = |bd: &Notes| -> Vec<String> {
            bd.0.lock()
                .unwrap()
                .iter()
                .filter(|a| a[0] == "note" && a[2].starts_with("Harness red"))
                .map(|a| a[2].clone())
                .collect()
        };

        // Opened session: below threshold notes it as ended; reaching threshold mails the
        // Concierge saying it ended rather than could not start.
        let root = testkit::TempDir::new("dwarf-tool-broke");
        let (bd, exec) = (Notes(Default::default()), LcLog(Default::default()));
        let opened = Broke {
            session: Some("s1"),
            why: WHY,
        };
        run_once(root.path(), &opened, &bd, &exec);
        run_once(root.path(), &opened, &bd, &exec);
        let notes = harness_notes(&bd);
        assert_eq!(notes.len(), 2, "{notes:?}");
        for note in &notes {
            assert!(
                note.contains("the session ended") && note.contains(WHY),
                "{note}"
            );
            assert!(!note.contains("could not start"), "{note}");
        }
        let calls = exec.0.lock().unwrap();
        let (_, args, body) = calls
            .iter()
            .find(|(p, a, _)| p == "env" && a.contains(&"mail".to_string()))
            .expect("streak threshold mails the Concierge");
        let subj = &args[args.iter().position(|a| a == "--subject").unwrap() + 1];
        assert!(subj.contains("ended:") && subj.contains(WHY), "{subj}");
        assert!(!subj.contains("cannot start"), "{subj}");
        assert!(
            body.contains("the session ended:") && body.contains(WHY),
            "{body}"
        );
        assert!(!body.contains("failed to start its session"), "{body}");

        // Unopened session (SessionOpened carries no session id): still reported as could not
        // start, never using the TurnEnded detail as an ended session.
        let root = testkit::TempDir::new("dwarf-tool-unopened");
        let (bd, exec) = (Notes(Default::default()), LcLog(Default::default()));
        let unopened = Broke {
            session: None,
            why: WHY,
        };
        run_once(root.path(), &unopened, &bd, &exec);
        let notes = harness_notes(&bd);
        let [note] = notes.as_slice() else {
            panic!("one harness red note: {notes:?}")
        };
        assert!(
            note.contains("the dwarf could not start its session"),
            "{note}"
        );
        assert!(!note.contains("the session ended"), "{note}");
        assert!(!note.contains(WHY), "{note}");
    }

    struct Launched(Mutex<Vec<(String, Vec<String>)>>);
    impl Launcher for Launched {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            self.0
                .lock()
                .unwrap()
                .push((spec.prog.clone(), spec.args.clone()));
            0
        }
    }

    fn model_of(args: &[String]) -> &str {
        let at = args.iter().position(|a| a == "--model").unwrap();
        &args[at + 1]
    }

    fn agent_named(root: &Path, name: &str, model: &str) -> (String, String) {
        let program = root.join(name);
        testkit::write_exe(&program, "#!/bin/sh\n");
        let program = program.display().to_string();
        let over = format!(
            "[persona.builder]\nmodel = \"{model}\"\nagent = \"{program}\"\n[persona.mender]\nmodel = \"mender-model\"\n"
        );
        (program, over)
    }

    /// The program and arguments `Run::session` launches for `rune` under `over`, or why it did not.
    fn launch_of(
        root: &Path,
        rune: &str,
        over: &str,
    ) -> (Result<(), String>, Vec<(String, Vec<String>)>) {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let launched = Launched(Default::default());
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_TOML".into(), spec_over(root, over));
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &launched,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                r.rune = Rune::from_vars(rune, &Default::default());
                r.resolve_sign_in()?;
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = root.join("run");
                r.session(root).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        let seen = launched.0.lock().unwrap().clone();
        (res, seen)
    }

    #[test_id(trvfe6c)]
    #[test]
    fn an_item_session_runs_its_personas_own_agent_on_its_model_and_another_persona_runs_the_installations(
    ) {
        let root = testkit::TempDir::new("dwarf-own-agent");
        let (program, over) = agent_named(root.path(), "own-agent", "own-model");
        let (res, seen) = launch_of(root.path(), "builder", &over);
        res.unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_eq!(seen[0].0, program);
        assert_eq!(model_of(&seen[0].1), "own-model");
        let (res, seen) = launch_of(root.path(), "mender", &over);
        res.unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert_ne!(seen[0].0, program);
        assert!(
            seen[0]
                .0
                .ends_with(&crate::tests::complete_vars()["SPIRA_AGENT"]),
            "{:?}",
            seen[0].0
        );
        assert_eq!(model_of(&seen[0].1), "mender-model");
    }

    #[test_id(tdpyfju)]
    #[test]
    fn a_persona_agent_that_does_not_exist_is_refused_by_name_and_nothing_is_launched() {
        let root = testkit::TempDir::new("dwarf-missing-agent");
        let over = "[persona.builder]\nmodel = \"m\"\nagent = \"absent/own-agent\"\n";
        let (res, seen) = launch_of(root.path(), "builder", over);
        let e = res.unwrap_err();
        assert!(e.contains("absent/own-agent"), "{e}");
        assert!(seen.is_empty(), "{seen:?}");
    }

    #[test_id(t4juzvk)]
    #[test]
    fn two_configs_differing_only_in_agent_and_model_claim_the_same_record_and_each_launches_its_own(
    ) {
        let claim_under = |over: &str| {
            let root = testkit::TempDir::new("dwarf-claim-agent");
            let store = Claimable {
                proposal: UNSTACKED,
                ..Default::default()
            };
            let spec = spec_over(root.path(), over);
            let mode = Mode::Directed(crate::direct::Direct {
                bead: "sp-x".into(),
                by: "concierge".into(),
                reason: "loop fix".into(),
                replaced: None,
            });
            claim_prepared(
                &store,
                &CountingBd(Default::default()),
                root.path(),
                mode,
                |r| {
                    r.conf.v.insert("SPIRA_TOML".into(), spec);
                },
                |_| {},
            );
            let holder = store.holder.lock().unwrap().clone();
            let calls = store.calls.lock().unwrap().clone();
            let root = root.path().display().to_string();
            let calls = calls
                .into_iter()
                .map(|c| c.into_iter().map(|a| a.replace(&root, "<run>")).collect())
                .collect::<Vec<Vec<String>>>();
            let launch_root = testkit::TempDir::new("dwarf-claim-launch");
            let (res, seen) = launch_of(launch_root.path(), "builder", over);
            res.unwrap();
            (holder, calls, seen)
        };
        let programs = testkit::TempDir::new("dwarf-claim-agents");
        let (one, plain) = agent_named(programs.path(), "agent-one", "model-one");
        let (two, own) = agent_named(programs.path(), "agent-two", "model-two");
        let (h1, c1, l1) = claim_under(&plain);
        let (h2, c2, l2) = claim_under(&own);
        let said = |h: &str, c: &[Vec<String>]| {
            c.iter()
                .map(|l| l.join(" ").replace(h, "<holder>"))
                .collect::<Vec<_>>()
        };
        assert!(!c1.is_empty());
        assert_eq!(
            (l1[0].0.as_str(), model_of(&l1[0].1)),
            (one.as_str(), "model-one")
        );
        assert_eq!(
            (l2[0].0.as_str(), model_of(&l2[0].1)),
            (two.as_str(), "model-two")
        );
        assert_eq!(said(&h1, &c1), said(&h2, &c2));
        for call in c1.iter().chain(&c2).flatten() {
            assert!(
                !call.contains("model-") && !call.contains("agent-"),
                "{call}"
            );
        }
    }

    /// A lifecycle store of several beads that models what a launch profile needs of it: the row
    /// keeps the first assignment a claim carries, and every claim and release is an event.
    #[derive(Default)]
    struct Profiled {
        rows: Mutex<BTreeMap<String, (String, String, Option<lifecycle::bead::LaunchAssignment>)>>,
        ready: Mutex<Vec<String>>,
        events: Mutex<Vec<String>>,
        assignments: Mutex<Vec<String>>,
        rejections: &'static str,
        cut_reply: std::sync::atomic::AtomicBool,
        /// What the fake adapter answers the readiness verb, by the profile asked about (`-`
        /// for none); open when unset.
        answers: Mutex<BTreeMap<String, Out>>,
        /// Every program run through this port, and each readiness question as `ready <profile>`.
        calls: Mutex<Vec<String>>,
        /// The sign-in directory (ninth argument) each claim carried.
        claim_dirs: Mutex<Vec<(String, String)>>,
    }
    impl Profiled {
        fn answer(&self, profile: &str, out: Out) {
            self.answers.lock().unwrap().insert(profile.into(), out);
        }
        fn asked(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|c| c.starts_with("ready "))
                .cloned()
                .collect()
        }
        fn ran(&self, prog: &str) -> bool {
            self.calls.lock().unwrap().iter().any(|c| c == prog)
        }
        fn file(&self, id: &str) {
            self.rows
                .lock()
                .unwrap()
                .insert(id.into(), ("READY".into(), String::new(), None));
        }
        fn record(&self, id: &str, a: lifecycle::bead::LaunchAssignment) {
            self.rows.lock().unwrap().get_mut(id).unwrap().2 = Some(a);
        }
        fn recorded(&self, id: &str) -> Option<lifecycle::bead::LaunchAssignment> {
            self.rows.lock().unwrap().get(id)?.2.clone()
        }
        fn state(&self, id: &str) -> String {
            self.rows.lock().unwrap()[id].0.clone()
        }
        fn events_of(&self, id: &str) -> Vec<String> {
            let tail = format!(" {id}");
            self.events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| e.ends_with(&tail) || e.contains(&format!("{tail} ")))
                .cloned()
                .collect()
        }
        fn release(&self, id: &str) {
            let mut rows = self.rows.lock().unwrap();
            let row = rows.get_mut(id).unwrap();
            if row.0 == "WORKING" {
                *row = ("READY".into(), String::new(), row.2.take());
                self.events.lock().unwrap().push(format!("release {id}"));
            }
        }
    }
    impl Exec for Profiled {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            self.calls.lock().unwrap().push(prog.to_string());
            if prog == system_paths::USR_BIN_ENV && args.iter().any(|a| a == "ready") {
                let file = std::fs::read_to_string(args.last().unwrap()).unwrap();
                let ask: serde_json::Value = serde_json::from_str(&file).unwrap();
                let profile = ask["profile"].as_str().unwrap_or("-").to_string();
                self.calls.lock().unwrap().push(format!("ready {profile}"));
                return self
                    .answers
                    .lock()
                    .unwrap()
                    .get(&profile)
                    .cloned()
                    .unwrap_or_else(|| Out::ok("open\n"));
            }
            match (prog, args.first().map(String::as_str)) {
                ("spira-claim", Some("stack")) => Out::ok(UNSTACKED),
                ("spira-claim", Some("rejections")) => Out::ok(self.rejections),
                ("spira-claim", Some("select")) => Out::ok(
                    self.ready
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|id| format!("-\t-\t-\t-\t-\t{id}\n"))
                        .collect::<String>(),
                ),
                ("spira-lc", Some("list")) => Out::ok("[]"),
                ("spira-lc", Some("unclaim")) => {
                    self.release(&args[1]);
                    Out::ok("")
                }
                ("spira-lc", Some("show")) => match self.rows.lock().unwrap().get(&args[1]) {
                    None => Out {
                        code: 1,
                        ..Default::default()
                    },
                    Some((state, holder, launch)) => {
                        let mut bead = serde_json::json!({"bead_id": args[1], "state": state, "holder": holder, "holds": []});
                        if let Some(l) = launch {
                            bead["launch"] = serde_json::to_value(l).unwrap();
                        }
                        Out::ok(serde_json::json!({ "bead": bead }).to_string())
                    }
                },
                ("spira-claim" | "spira-lc", _) => Out::ok(""),
                _ => Out {
                    code: 1,
                    ..Default::default()
                },
            }
        }
    }
    impl Seam for Profiled {
        fn call(&self, f: &str, a: &[String]) -> Out {
            match f {
                "lc_claim_bead" => {
                    self.claim_dirs
                        .lock()
                        .unwrap()
                        .push((a[0].clone(), a[8].clone()));
                    let mut rows = self.rows.lock().unwrap();
                    let row = rows.get_mut(&a[0]).unwrap();
                    if row.0 != "READY" {
                        return Out {
                            code: if row.1 == a[1] { 0 } else { 3 },
                            ..Default::default()
                        };
                    }
                    if let (None, Some(launch)) = (&row.2, a.get(9)) {
                        row.2 = Some(serde_json::from_str(launch).unwrap());
                        self.assignments.lock().unwrap().push(a[0].clone());
                    }
                    *row = ("WORKING".into(), a[1].clone(), row.2.take());
                    let profile = row
                        .2
                        .as_ref()
                        .map_or("-".to_string(), |l| l.profile.clone());
                    self.events
                        .lock()
                        .unwrap()
                        .push(format!("claim {profile} {}", a[0]));
                    let cut = self
                        .cut_reply
                        .swap(false, std::sync::atomic::Ordering::SeqCst);
                    Out {
                        code: if cut { 2 } else { 0 },
                        ..Default::default()
                    }
                }
                "release_own_claim" => {
                    self.release(&a[0]);
                    Out::ok("")
                }
                _ => Out::ok(""),
            }
        }
    }

    /// bd as the claim path reads it: a record, with no repository, for any bead shown.
    struct AnyBead;
    impl Bd for AnyBead {
        fn bd(&self, a: &[String]) -> Out {
            match a {
                [show, id, ..] if show == "show" => Out::ok(format!(r#"[{{"id":"{id}"}}]"#)),
                _ => Out::ok("[]"),
            }
        }
    }

    const PROFILE_AGENTS: [&str; 2] = ["agent-a", "agent-b"];

    /// The config over the complete fixture: profiles A and B on the agents `agents` made, A on
    /// `a_executor`, and the builder's `policy` and any `extra` persona keys.
    fn profiled_over(root: &Path, a_executor: &str, policy: &str, extra: &str) -> String {
        let agents = root.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        for name in PROFILE_AGENTS {
            testkit::write_exe(agents.join(name), "#!/bin/sh\n");
        }
        let a_executor = match a_executor {
            "local" => String::new(),
            far => format!(
                "executor = \"far\"\n[executor.far]\ncommand = [\"{}/{far}\", \"--zone\", \"z\"]\n",
                root.join("adapters").display()
            ),
        };
        let at = |n: &str| agents.join(n).display().to_string();
        // the executor key belongs to a profile table, so it follows the table's own keys
        let (a_head, a_tail) = a_executor
            .split_once("[executor.far]")
            .map_or((a_executor.clone(), String::new()), |(h, t)| {
                (h.to_string(), format!("[executor.far]{t}"))
            });
        format!(
            "{a_tail}[launch_profile.A]\n{a_head}agent = \"{}\"\nmodel = \"model-a\"\n\n[launch_profile.B]\nagent = \"{}\"\nmodel = \"model-b\"\n\n[persona.builder]\nmodel = \"persona-model\"\nlaunch_policy = {policy}\n{extra}\n[persona.mender]\nmodel = \"mender-model\"\n",
            at("agent-a"),
            at("agent-b"),
        )
    }

    /// One dwarf's pass over `store`'s ready set under the config `over`, with `paused` profiles'
    /// agents out of capacity: the lines it logged, the bead it claimed, and what `then` read off the run.
    fn profiled_pass<T>(
        root: &Path,
        store: &Profiled,
        over: &str,
        paused: &[&str],
        then: impl FnOnce(&mut Run) -> T,
    ) -> (Vec<String>, Option<String>, T) {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let run = root.join("run");
        std::fs::create_dir_all(&run).unwrap();
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_RUN".into(), run.display().to_string());
        vars.insert("SPIRA_TOML".into(), spec_over(root, over));
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            root.join("pause").display().to_string(),
        );
        vars.insert(
            "SPIRA_CAPACITY_PROBE_LAST".into(),
            root.join("probe-last").display().to_string(),
        );
        let sink = Mute::default();
        let mut out = None;
        with_run_launching(
            vars,
            &AnyBead,
            NoCommits,
            store,
            &|| 0,
            store,
            &sink,
            &NoLaunch,
            "",
            |r| {
                r.mode = Mode::Claim;
                r.claim_bin = "spira-claim".into();
                r.ledger = Ledger {
                    path: root.join("ledger.log"),
                    dry: false,
                };
                r.resolve_sign_in().unwrap();
                r.check_controller_agent().unwrap();
                for agent in PROFILE_AGENTS {
                    let program = root.join("agents").join(agent).display().to_string();
                    let acct = crate::capacity::Account {
                        rune: "builder",
                        dir: None,
                        agent: Some(&program),
                    };
                    let file = acct.pause_file(&r.conf);
                    if paused.contains(&agent) {
                        crate::capacity::pause_set_in(
                            &file,
                            acct.scope().as_deref(),
                            &root.join("capacity-ledger"),
                            0,
                            100_000,
                            100_000,
                            "fixture",
                            &spira_pub::report::Bus::Off,
                        );
                    } else {
                        let _ = std::fs::remove_file(&file);
                    }
                }
                let _ = r.claim();
                out = Some(then(r));
            },
        );
        let claimed = store
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|(_, row)| row.0 == "WORKING")
            .map(|(id, _)| id.clone());
        let lines = sink.0.lock().unwrap().clone();
        (lines, claimed, out.unwrap())
    }

    /// What a claimed profiled bead's session would run: its program, model and executor.
    fn runs_on(r: &mut Run) -> Option<(String, String, Option<crate::executor::Registered>)> {
        r.s.launch.as_ref()?;
        r.resolve_executor().unwrap();
        let argv = r.claude_argv(Path::new("system-prompt")).unwrap();
        Some((
            r.agent_bin().unwrap(),
            model_of(&argv).to_string(),
            r.s.executor.clone(),
        ))
    }

    fn id_mapping_to(profile: &str, weights: &BTreeMap<String, u32>, from: usize) -> String {
        (from..)
            .map(|i| format!("sp-p{i:03}"))
            .find(|id| spira_config::launch::pick(id, weights) == Some(profile))
            .unwrap()
    }

    fn weights(a: u32, b: u32) -> BTreeMap<String, u32> {
        [("A".to_string(), a), ("B".to_string(), b)].into()
    }

    #[test_id(tlpa001)]
    #[test]
    fn thirty_beads_filed_with_no_profile_are_claimed_each_on_its_assigned_profiles_agent_and_model(
    ) {
        let root = testkit::TempDir::new("dwarf-profiles-thirty");
        let over = profiled_over(root.path(), "local", "{ A = 2, B = 1 }", "");
        let agents = root.path().join("agents");
        let weights = weights(2, 1);
        let store = Profiled::default();
        let ids: Vec<String> = (0..30).map(|i| format!("sp-p{i:03}")).collect();
        let mut seen = BTreeMap::<String, usize>::new();
        for id in &ids {
            store.file(id);
            *store.ready.lock().unwrap() = vec![id.clone()];
            let (_, claimed, ran) = profiled_pass(root.path(), &store, &over, &[], runs_on);
            assert_eq!(claimed.as_deref(), Some(id.as_str()));
            let (agent, model, executor) = ran.unwrap();
            let want = spira_config::launch::pick(id, &weights).unwrap();
            assert_eq!(
                agent,
                agents
                    .join(format!("agent-{}", want.to_lowercase()))
                    .display()
                    .to_string()
            );
            assert_eq!(model, format!("model-{}", want.to_lowercase()));
            assert_eq!(executor, None);
            assert_eq!(store.recorded(id).unwrap().profile, want);
            *seen.entry(want.to_string()).or_default() += 1;
            store.release(id);
        }
        assert_eq!(seen, [("A".to_string(), 22), ("B".to_string(), 8)].into());
    }

    #[test_id(tlpa002)]
    #[test]
    fn a_dwarf_passes_over_a_bead_whose_profile_is_paused_claims_the_next_and_records_nothing_on_the_skipped(
    ) {
        let root = testkit::TempDir::new("dwarf-profiles-paused");
        let over = profiled_over(root.path(), "local", "{ A = 1, B = 1 }", "");
        let w = weights(1, 1);
        let agent_a = root.path().join("agents/agent-a").display().to_string();
        let on_a = id_mapping_to("A", &w, 0);
        let on_b = id_mapping_to("B", &w, 0);
        let store = Profiled::default();
        store.file(&on_a);
        store.file(&on_b);
        store.record(
            &on_a,
            lifecycle::bead::LaunchAssignment {
                profile: "A".into(),
                executor: "local".into(),
                agent: agent_a.clone(),
                model: "model-a".into(),
                policy_version: "old".into(),
            },
        );
        *store.ready.lock().unwrap() = vec![on_a.clone(), on_b.clone()];
        let (lines, _, _) = profiled_pass(root.path(), &store, &over, &["agent-a"], |_| ());
        assert_eq!(store.events_of(&on_b)[0], format!("claim B {on_b}"));
        assert!(
            store.events_of(&on_a).is_empty(),
            "{:?}",
            store.events.lock().unwrap()
        );
        assert_eq!(store.state(&on_a), "READY");
        assert!(
            lines
                .iter()
                .any(|l| l.contains(&on_a) && l.contains("profile A")),
            "{lines:?}"
        );
        store.release(&on_b);
        let before = store.events.lock().unwrap().len();
        *store.ready.lock().unwrap() = vec![on_a.clone()];
        let (_, claimed, _) = profiled_pass(root.path(), &store, &over, &["agent-a"], |_| ());
        assert_eq!(claimed, None);
        assert_eq!(
            store.events.lock().unwrap().len(),
            before,
            "a second pass records nothing"
        );
        let (_, claimed, ran) = profiled_pass(root.path(), &store, &over, &[], runs_on);
        assert_eq!(claimed.as_deref(), Some(on_a.as_str()));
        assert_eq!(ran.unwrap().0, agent_a);
    }

    #[test_id(tlpa003)]
    #[test]
    fn a_recorded_bead_keeps_its_agent_and_model_through_a_policy_change_and_runs_a_changed_executor_command(
    ) {
        let root = testkit::TempDir::new("dwarf-profiles-recorded");
        let w = weights(1, 1);
        let on_a = id_mapping_to("A", &w, 0);
        let store = Profiled::default();
        store.file(&on_a);
        *store.ready.lock().unwrap() = vec![on_a.clone()];
        let adapter = |name: &str| {
            root.path()
                .join("adapters")
                .join(name)
                .display()
                .to_string()
        };
        let before = profiled_over(root.path(), "adapter-1", "{ A = 1, B = 1 }", "");
        let (_, claimed, ran) = profiled_pass(root.path(), &store, &before, &[], runs_on);
        assert_eq!(claimed.as_deref(), Some(on_a.as_str()));
        assert_eq!(ran.unwrap().2.unwrap().argv[0], adapter("adapter-1"));
        store.release(&on_a);
        let after = profiled_over(root.path(), "adapter-2", "{ A = 0, B = 1 }", "");
        let (_, claimed, ran) = profiled_pass(root.path(), &store, &after, &[], runs_on);
        assert_eq!(claimed.as_deref(), Some(on_a.as_str()));
        let (agent, model, executor) = ran.unwrap();
        assert!(agent.ends_with("agents/agent-a"), "{agent}");
        assert_eq!(model, "model-a");
        assert_eq!(
            executor.unwrap().argv,
            [adapter("adapter-2").as_str(), "--zone", "z"]
        );
        assert_eq!(store.recorded(&on_a).unwrap().policy_version.len(), 64);
        let fresh = "sp-newly-filed";
        store.file(fresh);
        *store.ready.lock().unwrap() = vec![fresh.into()];
        profiled_pass(root.path(), &store, &after, &[], |_| ());
        assert_eq!(store.recorded(fresh).unwrap().profile, "B");
    }

    #[test_id(tlpa004)]
    #[test]
    fn a_recorded_executor_that_is_no_longer_registered_leaves_the_bead_ready_and_names_it() {
        let root = testkit::TempDir::new("dwarf-profiles-gone");
        let over = profiled_over(root.path(), "local", "{ A = 1, B = 1 }", "");
        let store = Profiled::default();
        store.file("sp-gone");
        store.record(
            "sp-gone",
            lifecycle::bead::LaunchAssignment {
                profile: "A".into(),
                executor: "vanished".into(),
                agent: "agent-a".into(),
                model: "model-a".into(),
                policy_version: "old".into(),
            },
        );
        *store.ready.lock().unwrap() = vec!["sp-gone".into()];
        let (lines, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
        assert_eq!(claimed, None);
        assert!(store.events.lock().unwrap().is_empty());
        let said = lines.iter().find(|l| l.contains("sp-gone")).unwrap();
        assert!(
            said.contains("profile A") && said.contains("\"vanished\""),
            "{lines:?}"
        );
    }

    #[test_id(tlpa007)]
    #[test]
    fn a_recorded_agent_that_is_not_an_executable_program_leaves_the_bead_ready_and_names_it() {
        let root = testkit::TempDir::new("dwarf-profiles-noagent");
        let over = profiled_over(root.path(), "local", "{ A = 1, B = 1 }", "");
        let store = Profiled::default();
        store.file("sp-noagent");
        let missing = root.path().join("no-such-agent");
        store.record(
            "sp-noagent",
            lifecycle::bead::LaunchAssignment {
                profile: "A".into(),
                executor: "local".into(),
                agent: missing.to_string_lossy().into_owned(),
                model: "model-a".into(),
                policy_version: "old".into(),
            },
        );
        *store.ready.lock().unwrap() = vec!["sp-noagent".into()];
        let (lines, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
        assert_eq!(claimed, None);
        assert!(store.events.lock().unwrap().is_empty());
        assert!(
            lines
                .iter()
                .any(|l| l.contains("sp-noagent") && l.contains("not an executable program")),
            "{lines:?}"
        );
    }

    /// A persona with no launch policy whose sessions run on the registered executor `far`, with `keys` as its own.
    fn far_persona_over(root: &Path, keys: &str) -> String {
        format!(
            "[executor.far]\ncommand = [\"{}/far\"]\n[persona.builder]\nmodel = \"persona-model\"\nexecutor = \"far\"\n{keys}\n[persona.mender]\nmodel = \"mender-model\"\n",
            root.join("adapters").display()
        )
    }

    fn one_ready_bead(id: &str) -> Profiled {
        let store = Profiled::default();
        store.file(id);
        *store.ready.lock().unwrap() = vec![id.into()];
        store
    }

    #[test_id(t1yq97t)]
    #[test]
    fn a_registered_persona_whose_agent_is_absent_on_the_controller_claims_on_the_executors_open_answer(
    ) {
        let root = testkit::TempDir::new("dwarf-far-agent");
        let over = far_persona_over(root.path(), "agent = \"absent/own-agent\"");
        let store = one_ready_bead("sp-far");
        let (lines, claimed, ran) = profiled_pass(root.path(), &store, &over, &[], |r| {
            r.resolve_executor().unwrap();
            (r.agent_bin().unwrap(), r.s.executor.is_some())
        });
        assert_eq!(claimed.as_deref(), Some("sp-far"), "{lines:?}");
        assert_eq!(ran, ("absent/own-agent".to_string(), true));
        assert_eq!(store.asked(), ["ready -"]);
        assert!(!store.ran("timeout"), "no capacity probe on the controller");
        assert!(store.recorded("sp-far").is_none());
    }

    #[test_id(tgrf21t)]
    #[test]
    fn a_registered_persona_whose_sign_in_is_absent_on_the_controller_claims_on_the_executors_open_answer(
    ) {
        let root = testkit::TempDir::new("dwarf-far-sign-in");
        let none = root.path().join("no-sign-in");
        let over = far_persona_over(
            root.path(),
            &format!("sign_ins = \"claude:{}\"", none.display()),
        );
        let store = one_ready_bead("sp-far");
        let (lines, claimed, dir) = profiled_pass(root.path(), &store, &over, &[], |r| {
            r.s.claude_config_dir.clone()
        });
        assert_eq!(claimed.as_deref(), Some("sp-far"), "{lines:?}");
        assert_eq!(dir, None);
        assert_eq!(store.asked(), ["ready -"]);
    }

    #[test_id(t5lbuks)]
    #[test]
    fn a_mixed_policy_passes_over_its_local_candidates_on_the_controllers_refusal_and_claims_the_registered_one(
    ) {
        let root = testkit::TempDir::new("dwarf-mixed");
        let over = profiled_over(
            root.path(),
            "far",
            "{ A = 1, B = 1 }",
            "agent = \"absent/own-agent\"",
        );
        let w = weights(1, 1);
        let (on_a, on_b) = (id_mapping_to("A", &w, 0), id_mapping_to("B", &w, 0));
        let store = Profiled::default();
        store.file(&on_a);
        store.file(&on_b);
        *store.ready.lock().unwrap() = vec![on_b.clone(), on_a.clone()];
        let (lines, claimed, dir) = profiled_pass(root.path(), &store, &over, &[], |r| {
            r.s.claude_config_dir.clone()
        });
        assert_eq!(claimed.as_deref(), Some(on_a.as_str()), "{lines:?}");
        assert_eq!(dir, None);
        assert_eq!(store.asked(), ["ready A"]);
        assert_eq!(store.state(&on_b), "READY");
        assert!(store.events_of(&on_b).is_empty());
        assert!(
            lines.iter().any(|l| l.contains(&on_b)
                && l.contains(
                    "persona.builder.agent \"absent/own-agent\" is not an executable program"
                )),
            "{lines:?}"
        );
    }

    #[test_id(t9oz4ja)]
    #[test]
    fn a_registered_claim_of_a_persona_that_also_signs_in_locally_carries_no_sign_in_directory() {
        let root = testkit::TempDir::new("dwarf-mixed-dir");
        let dir = signed_in_dir(root.path());
        let over = profiled_over(
            root.path(),
            "far",
            "{ A = 1, B = 1 }",
            &format!("sign_ins = \"claude:{}\"", dir.display()),
        );
        let w = weights(1, 1);
        let (on_a, on_b) = (id_mapping_to("A", &w, 0), id_mapping_to("B", &w, 0));
        let store = Profiled::default();
        store.file(&on_a);
        store.file(&on_b);
        for (id, want) in [(&on_a, ""), (&on_b, dir.to_str().unwrap())] {
            *store.ready.lock().unwrap() = vec![id.clone()];
            let _ = std::fs::remove_dir_all(root.path().join("run/builders-running.d"));
            let (lines, claimed, held) = profiled_pass(root.path(), &store, &over, &[], |r| {
                r.s.claude_config_dir.clone()
            });
            assert_eq!(claimed.as_deref(), Some(id.as_str()), "{lines:?}");
            assert_eq!(held.is_some(), !want.is_empty(), "{id}");
            assert_eq!(
                store.claim_dirs.lock().unwrap().last().unwrap(),
                &(id.clone(), want.to_string())
            );
        }
    }

    #[test_id(twx4lc2)]
    #[test]
    fn an_executor_that_reports_a_profile_unavailable_leaves_its_bead_ready_with_the_reason_and_the_next_claims(
    ) {
        for why in ["capacity until 14:00", "workspace /srv/work is full"] {
            let root = testkit::TempDir::new("dwarf-far-full");
            let over = profiled_over(root.path(), "far", "{ A = 1, B = 1 }", "");
            let w = weights(1, 1);
            let (on_a, on_b) = (id_mapping_to("A", &w, 0), id_mapping_to("B", &w, 0));
            let store = Profiled::default();
            store.file(&on_a);
            store.file(&on_b);
            store.answer("A", Out::ok(format!("unavailable {why}\n")));
            *store.ready.lock().unwrap() = vec![on_a.clone(), on_b.clone()];
            let (lines, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
            assert_eq!(claimed.as_deref(), Some(on_b.as_str()), "{lines:?}");
            assert_eq!(store.state(&on_a), "READY");
            assert!(store.events_of(&on_a).is_empty());
            assert!(store.recorded(&on_a).is_none());
            assert!(
                lines.iter().any(|l| l.contains(&on_a) && l.contains(why)),
                "{lines:?}"
            );
        }
    }

    #[test_id(t9xtmr0)]
    #[test]
    fn an_executor_that_cannot_answer_readiness_leaves_the_bead_unclaimed_and_is_named_with_its_stderr(
    ) {
        let cases = [
            Out::fail(3, "worker unreachable"),
            Out::fail(124, ""),
            Out::fail(2, "unknown verb ready"),
            Out::ok(""),
            Out::ok("open\nopen\n"),
            Out::ok("maybe\n"),
            Out::ok("unavailable\n"),
        ];
        for answer in cases {
            let root = testkit::TempDir::new("dwarf-far-unreadable");
            let over = profiled_over(root.path(), "far", "{ A = 1, B = 0 }", "");
            let w = weights(1, 0);
            let on_a = id_mapping_to("A", &w, 0);
            let store = one_ready_bead(&on_a);
            store.answer("A", answer.clone());
            let (lines, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
            assert_eq!(claimed, None, "{answer:?}");
            assert!(store.events.lock().unwrap().is_empty());
            let said = lines.iter().find(|l| l.contains(&on_a)).unwrap();
            assert!(
                said.contains("executor far")
                    && said.contains("`ready`")
                    && said.contains(answer.stderr.trim()),
                "{said}"
            );
        }
    }

    #[test_id(t7n6nk9)]
    #[test]
    fn a_recorded_registered_profile_is_asked_again_when_the_policy_would_now_assign_another() {
        let root = testkit::TempDir::new("dwarf-far-recorded");
        let over = profiled_over(root.path(), "far", "{ A = 0, B = 1 }", "");
        let store = one_ready_bead("sp-rec");
        store.record(
            "sp-rec",
            lifecycle::bead::LaunchAssignment {
                profile: "A".into(),
                executor: "far".into(),
                agent: root.path().join("agents/agent-a").display().to_string(),
                model: "model-a".into(),
                policy_version: "old".into(),
            },
        );
        let (_, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
        assert_eq!(claimed.as_deref(), Some("sp-rec"));
        assert_eq!(store.asked(), ["ready A"]);
        assert_eq!(store.recorded("sp-rec").unwrap().profile, "A");
    }

    #[test_id(t7mnozq)]
    #[test]
    fn a_profile_is_asked_once_for_every_candidate_of_a_claim_pass() {
        let root = testkit::TempDir::new("dwarf-far-memo");
        let over = profiled_over(root.path(), "far", "{ A = 1, B = 0 }", "");
        let store = Profiled::default();
        let ids = ["sp-m1", "sp-m2", "sp-m3"];
        for id in ids {
            store.file(id);
        }
        *store.ready.lock().unwrap() = ids.map(String::from).to_vec();
        store.answer("A", Out::ok("unavailable full\n"));
        profiled_pass(root.path(), &store, &over, &[], |_| ());
        assert_eq!(store.asked(), ["ready A"]);
    }

    #[test_id(tlpa005)]
    #[test]
    fn a_claim_whose_reply_was_cut_after_it_committed_leaves_one_assignment_and_one_live_claim() {
        let root = testkit::TempDir::new("dwarf-profiles-cut");
        let over = profiled_over(root.path(), "local", "{ A = 1, B = 1 }", "");
        let store = Profiled::default();
        store.file("sp-cut");
        *store.ready.lock().unwrap() = vec!["sp-cut".into()];
        store
            .cut_reply
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let (_, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
        assert_eq!(
            claimed.as_deref(),
            Some("sp-cut"),
            "the committed claim is read back as applied"
        );
        store.release("sp-cut");
        let (_, claimed, _) = profiled_pass(root.path(), &store, &over, &[], |_| ());
        assert_eq!(claimed.as_deref(), Some("sp-cut"));
        assert_eq!(
            *store.assignments.lock().unwrap(),
            ["sp-cut"],
            "one assignment record"
        );
        let live = store
            .rows
            .lock()
            .unwrap()
            .values()
            .filter(|r| r.0 == "WORKING")
            .count();
        assert_eq!(live, 1, "one WORKING claim");
    }

    #[test_id(tlpa006)]
    #[test]
    fn a_profiled_bead_rejected_twice_runs_the_personas_escalation_model_on_its_profiles_agent() {
        let root = testkit::TempDir::new("dwarf-profiles-escalated");
        let over = profiled_over(
            root.path(),
            "local",
            "{ A = 1, B = 1 }",
            "escalation_model = \"strong-model\"",
        );
        let store = Profiled {
            rejections: r#"{"rejections":2,"stronger_rejections":0,"history":[]}"#,
            ..Default::default()
        };
        let on_a = id_mapping_to("A", &weights(1, 1), 0);
        store.file(&on_a);
        *store.ready.lock().unwrap() = vec![on_a];
        let (_, _, ran) = profiled_pass(root.path(), &store, &over, &[], runs_on);
        let (agent, model, _) = ran.unwrap();
        assert!(agent.ends_with("agents/agent-a"), "{agent}");
        assert_eq!(model, "strong-model");
    }

    /// A launcher whose session asks `door` three things while it runs: its own item, another
    /// item, and its own item as another persona. Each answer's exit code is kept.
    struct Asks(Mutex<Vec<i64>>);
    impl Launcher for Asks {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            use std::io::{Read, Write};
            for argv in [
                ["work", "sp-x", "show", ""],
                ["work", "sp-y", "show", ""],
                ["work", "sp-x", "done", "--actor"],
            ] {
                let argv: Vec<&str> = argv.iter().copied().filter(|a| !a.is_empty()).collect();
                let argv = if argv.last() == Some(&"--actor") {
                    [argv, vec!["steward"]].concat()
                } else {
                    argv
                };
                let mut s =
                    std::os::unix::net::UnixStream::connect(&spec.env["SPIRA_LC_SOCKET"]).unwrap();
                s.write_all(format!("{}\n", serde_json::json!(argv)).as_bytes())
                    .unwrap();
                let mut answer = String::new();
                s.read_to_string(&mut answer).unwrap();
                let head: serde_json::Value =
                    serde_json::from_str(answer.lines().next().unwrap()).unwrap();
                self.0
                    .lock()
                    .unwrap()
                    .push(head["exit_code"].as_i64().unwrap());
            }
            0
        }
    }

    #[test_id(tgv9gaz)]
    #[test]
    fn a_session_asks_the_service_only_for_its_own_item_as_its_own_rune() {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let root = testkit::TempDir::new("dwarf-door-asks");
        let service = std::os::unix::net::UnixListener::bind(root.join("lc.sock")).unwrap();
        let reached = std::thread::spawn(move || {
            use std::io::{BufRead, Write};
            let (mut s, _) = service.accept().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(&s).read_line(&mut line).unwrap();
            s.write_all(b"{\"exit_code\":0,\"len\":0}\n").unwrap();
            line
        });
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert(
            "SPIRA_LC_SOCKET".into(),
            root.join("lc.sock").display().to_string(),
        );
        let asks = Asks(Default::default());
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &asks,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                r.conf.run = root.join("run");
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.session(root.path()).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        assert_eq!(*asks.0.lock().unwrap(), vec![0, 3, 3]);
        assert_eq!(reached.join().unwrap().trim(), r#"["work","sp-x","show"]"#);
    }

    #[test_id(t5pg2t3)]
    #[test]
    fn a_session_is_given_its_own_door_and_never_the_services_socket() {
        let root = testkit::TempDir::new("dwarf-door-env");
        let env = session_env_signed(root.path(), "builder", &builder_names(None), None);
        let given = env
            .get("SPIRA_LC_SOCKET")
            .expect("the session is given a socket");
        assert_eq!(
            given,
            &root.join("run/sp-x.door.sock").display().to_string()
        );
        assert!(
            !root.join("run/sp-x.door.sock").exists(),
            "the door closes with the session"
        );
    }

    #[test_id(tb5xk0n)]
    #[test]
    fn a_declared_binary_the_release_does_not_ship_or_named_by_a_path_refuses_the_start() {
        let root = testkit::TempDir::new("dwarf-rune-bins-refused");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        testkit::write_exe(root.join("bin/queue"), "#!/bin/sh\n");
        let model_bin = root.join("model-bin").display().to_string();
        for name in ["absent", "../bin/queue"] {
            let got = crate::restrict::link_rune_bins(
                "builder",
                &[name.to_string()],
                &model_bin,
                &root.join("env/bin"),
                &root.join("sp-x.bin"),
                |p| p.exists(),
            );
            let why = got.expect_err(name);
            assert!(why.contains("refusing to start"), "{why}");
        }
    }

    #[test_id(tu7pin1)]
    #[test]
    fn a_declared_binary_the_release_lacks_is_linked_from_the_pinned_env() {
        let root = testkit::TempDir::new("dwarf-rune-bins-env");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("env/bin")).unwrap();
        testkit::write_exe(root.join("env/bin/uv"), "#!/bin/sh\n");
        let model_bin = root.join("model-bin").display().to_string();
        let dir = root.join("sp-x.bin");
        crate::restrict::link_rune_bins(
            "builder",
            &["uv".to_string()],
            &model_bin,
            &root.join("env/bin"),
            &dir,
            |p| p.exists(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_link(dir.join("uv")).unwrap(),
            root.join("env/bin/uv")
        );
    }

    #[test_id(tx8027e)]
    #[test]
    fn a_rune_that_declares_binaries_finds_them_on_its_path_and_no_other_rune_does() {
        let root = testkit::TempDir::new("dwarf-rune-bins");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        testkit::write_exe(root.join("bin/spira-lc"), "#!/bin/sh\n");
        testkit::write_exe(root.join("bin/queue"), "#!/bin/sh\n");
        let declared: BTreeMap<String, String> =
            [("RUNE_BINS".to_string(), "spira-lc".to_string())].into();
        let env = session_env_declaring(
            root.path(),
            "builder",
            &builder_names(None),
            None,
            &declared,
        );
        let extra = root.join("run/sp-x.bin");
        assert!(
            env["PATH"]
                .split(':')
                .any(|d| d == extra.display().to_string()),
            "{}",
            env["PATH"]
        );
        let shipped = std::fs::canonicalize(root.join("bin/spira-lc")).unwrap();
        assert_eq!(
            env["LINKED_AT_LAUNCH"],
            format!("spira-lc={}", shipped.display()),
            "only what the rune declares"
        );
        assert!(!extra.exists(), "the links go with the session");

        let plain = session_env_signed(root.path(), "builder", &builder_names(None), None);
        assert!(!plain["PATH"].contains("sp-x.bin"), "{}", plain["PATH"]);
    }

    /// The lifecycle and claim tools as the sign-in tests ask them: what was run, and how many
    /// times the item was sent back.
    #[derive(Default)]
    struct Asked {
        ran: Mutex<Vec<Vec<String>>>,
        rejections: usize,
    }
    impl Exec for Asked {
        fn exec(&self, prog: &str, args: &[String], i: Option<Vec<u8>>, c: Option<&Path>) -> Out {
            let mut line = vec![prog.to_string()];
            line.extend(args.iter().cloned());
            self.ran.lock().unwrap().push(line);
            if prog == "spira-claim" {
                return Out::ok(format!(
                    r#"{{"rejections":{},"history":[]}}"#,
                    self.rejections
                ));
            }
            Lc.exec(prog, args, i, c)
        }
    }

    /// Writes the saga a session would leave: Claude's own output for `dwarf` to translate, or the
    /// header the adapter writes under the name it was given.
    struct SagaWriting(Mutex<Vec<SessionSpec>>);
    impl Launcher for SagaWriting {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            self.0.lock().unwrap().push(spec.clone());
            match &spec.boxed {
                None => {
                    let init =
                        r#"{"type":"system","subtype":"init","model":"claude-x","session_id":"s"}"#;
                    std::fs::write(&spec.log, format!("{init}\n")).unwrap();
                }
                Some(bx) => {
                    let after = |flag: &str| {
                        let at = bx.outer.iter().position(|a| a == flag).unwrap();
                        bx.outer[at + 1].clone()
                    };
                    let opened = saga::make::opened()
                        .replace("\"stand-in\"", &format!("\"{}\"", after("--tool")));
                    std::fs::write(after("--saga"), opened).unwrap();
                }
            }
            0
        }
    }

    /// One builder session under `over`, the claude account at `claude_used` of its window.
    fn listed_session(
        root: &Path,
        over: &str,
        claude: &Path,
        claude_used: Option<f64>,
        exec: &Asked,
    ) -> SessionSpec {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let launched = SagaWriting(Default::default());
        let release = root.join("release");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        for name in ["saga-adapter", "dwarf"] {
            testkit::write_exe(release.join("bin").join(name), "#!/bin/sh\n");
        }
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_TOML".into(), spec_over(root, over));
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            exec,
            &|| 1_000_000,
            &Seams(Default::default()),
            &Mute::default(),
            &launched,
            "",
            |r| {
                r.s.logf = Some(root.join("log"));
                let _ = std::fs::remove_file(root.join("log"));
                let _ = std::fs::remove_file(root.join("log.saga"));
                r.rune = Rune::from_vars("builder", &Default::default());
                r.rune.builds = true;
                r.rune.reactive = true;
                r.s.repo_name = "spira".into();
                crate::tests::publish_shares(&root.join("build"));
                r.conf.v.insert(
                    spira_config::build_dir::BASE_ENV.into(),
                    root.join("build").display().to_string(),
                );
                let bin = root.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.d.env
                    .set(spira_config::RELEASE_ENV, &release.display().to_string());
                r.conf.run = root.join("run");
                std::fs::create_dir_all(&r.conf.run).unwrap();
                for (file, text) in [("system", "Be a builder.\n"), ("task", "Do it.\n")] {
                    let name = format!("{}.{file}.md", r.s.bead);
                    std::fs::write(r.conf.run.join(name), text).unwrap();
                }
                let _ = std::fs::remove_dir_all(r.conf.run.join("account-reading.d"));
                let _ = std::fs::remove_dir_all(r.conf.run.join("builders-running.d"));
                kept_usage(&r.conf.run, "builder", &r.conf.s("SPIRA_TOML"), r.now());
                if let Some(util) = claude_used {
                    let window =
                        serde_json::json!({"utilization": util, "resetsAt": r.now() + 3600});
                    spira_config::claude_usage::record(
                        r.run_dir(),
                        claude,
                        &(None, Some(window)),
                        r.now(),
                        r.now(),
                    )
                    .unwrap();
                }
                r.resolve_sign_in()?;
                r.session(root).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let spec = launched.0.lock().unwrap().remove(0);
        spec
    }

    /// The `[tool.stand]` declaration, its signed-in home, and a builder listing `entries`.
    fn listing(entries: &[String]) -> String {
        let listed: Vec<String> = entries.iter().map(|e| format!("\"{e}\"")).collect();
        format!(
            "[tool.stand]\ncommand = [\"~/stand\", \"acp\"]\n{USAGE_OK}[persona.builder]\nmodel = \"claude-x\"\nsign_ins = [{}]\n",
            listed.join(", ")
        )
    }

    fn stand_home(root: &Path) -> PathBuf {
        let home = root.join("stand-home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("auth"), "x").unwrap();
        home
    }

    fn ran_facts(exec: &Asked) -> Vec<String> {
        exec.ran
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a.iter().any(|w| w == "ran") && a[1] == "fact")
            .map(|a| a.last().unwrap().clone())
            .collect()
    }

    #[test_id(tsi0002)]
    #[test]
    fn a_session_runs_on_the_tool_of_the_sign_in_picked_and_its_saga_fact_and_commits_name_it() {
        let root = testkit::TempDir::new("dwarf-signin-tools");
        let claude = signed_in_dir(root.path());
        let home = stand_home(root.path());
        let both = listing(&[
            format!("claude:{}", claude.display()),
            format!("stand:{}", home.display()),
        ]);
        let exec = Asked::default();
        let saga = root.path().join("log.saga");

        // Neither account has a reading: the list order decides, as it always has.
        let spec = listed_session(root.path(), &both, &claude, None, &exec);
        assert!(spec.boxed.is_none());
        assert_eq!(
            spec.env[system_paths::boxed::RAN_ENV],
            "claude-code claude-x"
        );
        assert_eq!(spec.env["CLAUDE_CONFIG_DIR"], claude.display().to_string());
        assert_eq!(
            saga::read_ran(&saga, "=== spira attempt").unwrap(),
            "claude-code claude-x"
        );

        // A Claude account with less than a session of room loses to a tool with no reading.
        let spec = listed_session(root.path(), &both, &claude, Some(0.995), &exec);
        let bx = spec.boxed.as_ref().expect("the tool's box");
        assert_eq!(bx.tool.signin, home.display().to_string());
        let builds = bx.builds.as_ref().expect("the box's build pool");
        assert_eq!(builds.bases, [root.path().join("build")]);
        assert_eq!(builds.repo, "spira");
        assert!(
            !spec.env.contains_key("CLAUDE_CONFIG_DIR"),
            "{:?}",
            spec.env
        );
        assert_eq!(
            saga::read_ran(&saga, "=== spira attempt").unwrap(),
            "stand untold"
        );
        assert_eq!(ran_facts(&exec), ["claude-code claude-x", "stand untold"]);

        // Taken off the list, it takes no further session.
        let off = listing(&[format!("claude:{}", claude.display())]);
        let spec = listed_session(root.path(), &off, &claude, Some(0.5), &exec);
        assert!(spec.boxed.is_none(), "{spec:?}");
    }

    #[test_id(tvbxp97)]
    #[test]
    fn a_pick_never_runs_a_boxed_tools_usage_command_and_has_one_box_read_it_per_window() {
        struct Readers(std::sync::Mutex<Vec<String>>);
        impl crate::restrict::UsageReaders for Readers {
            fn start(&self, entry: &SignInEntry) {
                self.0.lock().unwrap().push(entry.to_string());
            }
        }
        let root = testkit::TempDir::new("dwarf-signin-usage");
        let home = stand_home(root.path());
        let script = root.path().join("usage");
        testkit::write_exe(
            &script,
            &format!(
                "#!/bin/sh\necho x >> '{}'\n",
                root.path().join("host-calls").display()
            ),
        );
        let run = root.path().join("run");
        let entry = SignInEntry::parse(&format!("stand:{}", home.display())).unwrap();
        let over = format!(
            "{}\n[tool.stand]\ncommand = [\"~/stand\", \"acp\"]\nusage_command = [\"{}\"]\nusage_window_secs = 7\n",
            builder_names(None),
            script.display()
        );
        let spec = spec_over(root.path(), &over);
        let readers = Readers(Default::default());
        let at = |t: i64| {
            crate::restrict::sign_in_checked(
                "builder",
                &spec,
                std::slice::from_ref(&entry),
                &run,
                &run.join("capacity-pause"),
                t,
                None,
                false,
                &readers,
                &crate::account_pick::TEST_PARAMS,
            )
        };
        for t in 100..110 {
            let refused = at(t).expect_err("no reading is no builder").text;
            assert!(refused.contains("usage unknown"), "{refused}");
        }
        assert_eq!(
            readers.0.lock().unwrap().len(),
            2,
            "windows of 7 s: 100, 107"
        );
        assert!(!root.path().join("host-calls").exists());

        let key = spira_config::tool_usage::key(&entry);
        let src = crate::restrict::usage_source(
            "stand",
            &spira_config::ToolSection::default(),
            &entry.path,
        );
        let failed = |why: &str| {
            spira_config::tool_usage::refresh_with(
                &run,
                &spira_config::tool_usage::Source {
                    window_secs: 1,
                    ..src.clone()
                },
                200,
                || Err(why.to_string()),
            )
        };
        let answer = format!(
            r#"{{"five_hour":{{"utilization":0.1,"resets_at":{}}}}}"#,
            4_102_444_800i64
        );
        assert!(spira_config::tool_usage::refresh_with(
            &run,
            &src,
            150,
            || Ok(answer)
        ));
        assert!(at(151).is_ok());
        assert!(failed("call failed: Error: Please sign in"));
        let refused = at(201).expect_err("a failed call leaves no builder on the older reading");
        assert!(refused.text.contains("usage unknown"), "{}", refused.text);
        assert!(spira_config::tool_usage::read(&run, &key)
            .unwrap()
            .failed
            .is_some());
    }

    #[test_id(tsi0003)]
    #[test]
    fn a_missing_sign_in_of_each_tool_is_refused_naming_the_entry_the_tool_and_how_to_sign_in() {
        /// A podman that holds no volume.
        struct NoVolume;
        impl Exec for NoVolume {
            fn exec(&self, _: &str, _: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
                Out {
                    code: 1,
                    ..Out::ok("")
                }
            }
        }
        let root = testkit::TempDir::new("dwarf-signin-missing");
        let empty = root.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let over = format!("[tool.agy]\ncommand = [\"agy\", \"acp\"]\nhook = \"agy\"\n{USAGE_OK}\
                    [tool.codex]\ncommand = [\"~/bin/codex-acp\"]\nsigned_in = \"auth.json\"\n{USAGE_OK}");
        let spec = spec_over(root.path(), &over);
        let run = root.path().join("run");
        for (entry, how) in [
            (
                format!("claude:{}", empty.display()),
                format!("CLAUDE_CONFIG_DIR={} claude, then /login", empty.display()),
            ),
            (
                "agy:agy-home".to_string(),
                "HOME=$(podman volume inspect -f '{{.Mountpoint}}' agy-home) agy".to_string(),
            ),
            (
                format!("codex:{}", empty.display()),
                format!("HOME={0} {0}/bin/codex-acp", empty.display()),
            ),
        ] {
            let listed = [spira_config::SignInEntry::parse(&entry).unwrap()];
            let refused = crate::restrict::sign_in_checked(
                "builder",
                &spec,
                &listed,
                &run,
                &run.join("capacity-pause"),
                0,
                Some(&NoVolume),
                true,
                &crate::restrict::NoReaders,
                &crate::account_pick::TEST_PARAMS,
            )
            .unwrap_err()
            .text;
            let tool = match listed[0].tool.as_str() {
                "claude" => "Claude Code",
                other => other,
            };
            assert!(
                refused.contains(&format!("persona.builder.sign_ins names {entry}"))
                    && refused.contains(&format!("no {tool} sign-in"))
                    && refused.contains(&how),
                "{refused}"
            );
        }
    }

    #[test_id(tsi0004)]
    #[test]
    fn an_item_of_a_left_out_repository_or_sent_back_twice_takes_another_listed_sign_in() {
        let root = testkit::TempDir::new("dwarf-signin-item");
        let claude = signed_in_dir(root.path());
        let home = stand_home(root.path());
        let checkout = root.path().join("out");
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        let stand = format!("stand:{}", home.display());
        let chosen = |entries: &[String], left_out: &str, repo: &str, rejections: usize| {
            // The Claude sign-in has two sessions of room and the tool nine, so the rune's own pick is the tool.
            let over = format!(
                "{}[repo.out]\npath = \"{}\"\nmode = \"queue.local\"\nbase = \"local/main\"\n",
                listing(entries).replace(
                    "[persona.builder]",
                    &format!("left_out_repos = \"{left_out}\"\n[persona.builder]")
                ),
                checkout.display()
            );
            let mut vars = crate::tests::complete_vars();
            vars.insert("SPIRA_REPO".into(), "shared".into());
            vars.remove("SPIRA_REPO_MAP");
            vars.insert("SPIRA_TOML".into(), spec_over(root.path(), &over));
            vars.insert(
                "SPIRA_RUN".into(),
                root.path().join("run").display().to_string(),
            );
            let bd = RepoBd(Box::leak(format!("repo:{repo}").into_boxed_str()));
            let exec = Asked {
                rejections,
                ..Default::default()
            };
            with_run_launching(
                vars,
                &bd,
                Dirty(vec![]),
                &exec,
                &|| 0,
                &Seams(Default::default()),
                &Mute::default(),
                &Capture(Default::default()),
                "",
                |r| {
                    let (now, full) = (
                        r.now(),
                        serde_json::json!({"utilization": 0.98, "resetsAt": r.now() + 160 * 3600}),
                    );
                    let _ = std::fs::remove_dir_all(r.run_dir().join("builders-running.d"));
                    kept_usage(r.run_dir(), "builder", &r.conf.s("SPIRA_TOML"), now);
                    spira_config::claude_usage::record(
                        r.run_dir(),
                        &claude,
                        &(None, Some(full)),
                        now,
                        now,
                    )
                    .unwrap();
                    r.resolve_sign_in().unwrap();
                    assert!(r.s.tool_sign_in.is_some(), "the rune's pick is the tool");
                    r.sign_in_for("sp-x", false).map(|c| c.map(|c| c.dir))
                },
            )
        };
        let both = [stand.clone(), format!("claude:{}", claude.display())];
        let only = [stand.clone()];
        assert_eq!(chosen(&both, "out", "out", 0), Ok(Some(claude.clone())));
        assert_eq!(chosen(&both, "out", "elsewhere", 0), Ok(None));
        assert_eq!(chosen(&both, "out", "elsewhere", 1), Ok(None));
        assert_eq!(
            chosen(&both, "out", "elsewhere", 2),
            Ok(Some(claude.clone()))
        );
        // A name that is no repository leaves nothing out, so the tool takes no item at all.
        assert_eq!(
            chosen(&both, "misspelt", "elsewhere", 0),
            Ok(Some(claude.clone()))
        );
        let passed = chosen(&only, "out", "out", 0).unwrap_err();
        assert!(passed.contains("leaves repo:out out"), "{passed}");
        let passed = chosen(&only, "out", "elsewhere", 2).unwrap_err();
        assert!(passed.contains("sent back twice"), "{passed}");
    }

    #[test_id(t9kj8q5)]
    #[test]
    fn a_rune_with_two_directories_signs_in_on_the_one_with_the_lower_usage_and_logs_both_scores() {
        let root = testkit::TempDir::new("dwarf-signin-pick");
        let a = signed_in_dir(root.path());
        let b = root.path().join("accounts/second");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::copy(a.join(".credentials.json"), b.join(".credentials.json")).unwrap();
        let over = format!(
            "[persona.builder]\nmodel = \"claude-x\"\nsign_ins = [\"claude:{}\", \"claude:{}\"]\n",
            a.display(),
            b.display()
        );
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_TOML".into(), spec_over(root.path(), &over));
        vars.insert(
            "SPIRA_RUN".into(),
            root.path().join("run").display().to_string(),
        );
        let sink = Loud::default();
        let chosen = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 1_000_000,
            &Seams(Default::default()),
            &sink,
            &Capture(Default::default()),
            "",
            |r| {
                let now = r.now();
                let reading = |util: f64| {
                    (
                        None,
                        Some(
                            serde_json::json!({"utilization": util, "resetsAt": now + 100 * 3600}),
                        ),
                    )
                };
                std::fs::create_dir_all(r.run_dir()).unwrap();
                spira_config::claude_usage::record(r.run_dir(), &a, &reading(0.97), now, now)
                    .unwrap();
                spira_config::claude_usage::record(r.run_dir(), &b, &reading(0.40), now, now)
                    .unwrap();
                r.resolve_sign_in().unwrap();
                r.s.claude_config_dir.clone()
            },
        );
        assert_eq!(chosen, Some(b.clone()));
        let lines = sink.0.lock().unwrap().join("\n");
        let picks: Vec<&str> = lines.lines().filter(|l| l.contains("ACCOUNT:")).collect();
        assert_eq!(picks.len(), 1, "{lines}");
        assert!(
            picks[0].contains(&format!("signing in on {}", b.display()))
                && picks[0].contains("week 3% left")
                && picks[0].contains("week 60% left")
                && picks[0].contains("(its turn)")
                && picks[0].contains("not plenty: less of its week left"),
            "{}",
            picks[0]
        );
    }

    /// A launcher whose agent writes its first line only on the launch numbered `speaks_at`,
    /// and otherwise is ended for its silence.
    struct Halting {
        dirs: Mutex<Vec<Option<String>>>,
        speaks_at: usize,
    }
    impl Launcher for Halting {
        fn run(&self, spec: &SessionSpec, stop: &Stop) -> i32 {
            let mut dirs = self.dirs.lock().unwrap();
            dirs.push(spec.env.get("CLAUDE_CONFIG_DIR").cloned());
            if dirs.len() != self.speaks_at {
                stop.mark_silent(crate::session::Silent {
                    waited_s: 60,
                    procs: vec![],
                });
                return 143;
            }
            use std::io::Write;
            let mut log = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&spec.log)
                .unwrap();
            writeln!(log, "{{}}").unwrap();
            0
        }
    }

    /// The store of a mender's item `sp-x`, whose failure is WAITING; keeps every mending write.
    #[derive(Default)]
    struct MendingStore(Mutex<Vec<String>>);
    impl Exec for MendingStore {
        fn exec(&self, prog: &str, args: &[String], i: Option<Vec<u8>>, d: Option<&Path>) -> Out {
            match (prog, args.first().map(String::as_str)) {
                ("spira-lc", Some("mending")) if args[1] == "list" => Out::ok(
                    r#"[{"batch_id":"b1","pass":2,"suite":"s","state":"WAITING","mender":"sp-x"}]"#,
                ),
                ("spira-lc", Some("mending")) => {
                    self.0.lock().unwrap().push(args[1..].join(" "));
                    Out::ok("")
                }
                _ => Lc.exec(prog, args, i, d),
            }
        }
    }

    /// `Run::session` for `rune` signing in on either of two directories, and whether each had a
    /// turn, the first listed first.
    fn quiet_session(
        rune: &str,
        speaks_at: usize,
    ) -> (Result<(), Abort>, Halting, MendingStore, [Option<u64>; 2]) {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let root = testkit::TempDir::new("dwarf-quiet");
        let w = root.path().to_path_buf();
        let a = signed_in_dir(&w);
        let b = w.join("accounts/second");
        std::fs::create_dir_all(&b).unwrap();
        std::fs::copy(a.join(".credentials.json"), b.join(".credentials.json")).unwrap();
        let over = format!(
            "[persona.{rune}]\nmodel = \"claude-x\"\nsign_ins = [\"claude:{}\", \"claude:{}\"]\n",
            a.display(),
            b.display()
        );
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_TOML".into(), spec_over(&w, &over));
        vars.insert("SPIRA_RUN".into(), w.join("run").display().to_string());
        vars.insert("SPIRA_MENDER_DEADLINE_SECS".into(), "417".into());
        let launcher = Halting {
            dirs: Default::default(),
            speaks_at,
        };
        let store = MendingStore::default();
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &store,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &launcher,
            "",
            |r| {
                r.rune = Rune::from_vars(rune, &Default::default());
                r.s.bead = "sp-x".into();
                r.s.logf = Some(w.join("log"));
                r.conf.run = w.join("run");
                std::fs::create_dir_all(r.run_dir()).unwrap();
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.resolve_sign_in().unwrap();
                let res = r.session(&w);
                let turns = crate::account_turns::read(r.run_dir(), rune);
                let last =
                    [&a, &b].map(|d| turns.last(&format!("claude:{}", d.display()), Some(0)));
                (res, last)
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        (res.0, launcher, store, res.1)
    }

    #[test_id(tiiit9d)]
    #[test]
    fn a_silent_start_is_started_again_on_the_other_sign_in() {
        let (res, launcher, _, turns) = quiet_session("builder", 2);
        assert_eq!(res, Ok(()));
        assert_eq!(
            turns,
            [Some(1), Some(2)],
            "each launch is that account's turn"
        );
        let dirs = launcher.dirs.into_inner().unwrap();
        assert_eq!(dirs.len(), 2);
        assert_ne!(dirs[0], dirs[1]);
    }

    #[test_id(tbn7y8i)]
    #[test]
    fn the_third_silent_start_ends_the_run_and_tells_a_menders_round_when_it_was_taken() {
        let (res, launcher, store, _) = quiet_session("mender", 0);
        assert_eq!(res, Err(Abort::Silent));
        let dirs = launcher.dirs.into_inner().unwrap();
        assert_eq!(dirs.len(), 3);
        assert_eq!(dirs[1], dirs[2], "no sign-in left: it stays on the last");
        let writes = store.0.into_inner().unwrap();
        assert_eq!(writes.len(), 3, "{writes:?}");
        assert!(writes[0].starts_with("pickup b1 --pass 2 --suite s --deadline-secs 417"));
        assert!(writes[1].contains("taken at 1970-01-01T00:00:00Z, silent since"));
        assert!(writes[2].contains("Unsure"));

        let d = crate::decide::disposition(&crate::decide::DispositionIn {
            silent_start: true,
            ..Default::default()
        });
        assert!(!d.charge);
    }

    #[test_id(t6jejy0)]
    #[test]
    fn a_menders_failure_is_picked_up_at_its_first_line_with_the_declared_deadline() {
        let (res, _, store, _) = quiet_session("mender", 1);
        assert_eq!(res, Ok(()));
        assert_eq!(
            store.0.into_inner().unwrap(),
            ["pickup b1 --pass 2 --suite s --deadline-secs 417 --actor mender"]
        );
    }

    #[test_id(tn4us7p)]
    #[test]
    fn with_the_key_unset_a_config_dir_exported_to_the_dwarf_changes_nothing() {
        let root = testkit::TempDir::new("dwarf-signin-unset");
        let over = builder_names(None);
        let plain = session_env_signed(root.path(), "builder", &over, None);
        let exported = session_env_signed(
            root.path(),
            "builder",
            &over,
            Some(root.path().join("elsewhere").to_str().unwrap()),
        );
        assert!(!plain.contains_key("CLAUDE_CONFIG_DIR"), "{plain:?}");
        assert_eq!(plain, exported);
    }

    #[derive(Default)]
    struct Loud(Mutex<Vec<String>>);
    impl Sink for Loud {
        fn out(&self, line: &str) {
            self.0.lock().unwrap().push(line.to_string());
        }
        fn err(&self, line: &str) {
            self.0.lock().unwrap().push(line.to_string());
        }
    }

    #[test_id(tqzoy0y)]
    #[test]
    fn a_runes_directory_with_no_sign_in_refuses_the_run_before_any_claim_or_launch() {
        let root = testkit::TempDir::new("dwarf-signin-refused");
        let empty = root.path().join("accounts/builder");
        std::fs::create_dir_all(&empty).unwrap();
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert(
            "SPIRA_TOML".into(),
            spec_over(root.path(), &builder_names(Some(&empty))),
        );
        let (cap, seam, sink) = (
            Capture(Default::default()),
            Seams(Default::default()),
            Loud::default(),
        );
        let rc = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &seam,
            &sink,
            &cap,
            "",
            |r| {
                r.rune.labels = r.conf.s("SPIRA_SCOPE_LABEL");
                r.main()
            },
        );
        assert_eq!(rc, 1);
        assert!(cap.0.lock().unwrap().is_empty(), "the launcher ran");
        assert!(
            seam.0.lock().unwrap().is_empty(),
            "{:?}",
            seam.0.lock().unwrap()
        );
        let lines = sink.0.lock().unwrap().join("\n");
        let login = "/login"; // not a path: the client's login command
        for want in [
            &empty.display().to_string(),
            login,
            "spira-config unset persona.builder.sign_ins",
        ] {
            assert!(lines.contains(want), "{want} not in {lines}");
        }
    }

    #[test_id(t3xfo1f)]
    #[test]
    fn a_rune_whose_agent_program_does_not_exist_refuses_before_any_claim_or_launch_and_records_it()
    {
        let root = testkit::TempDir::new("dwarf-agent-refused");
        let absent = root.path().join("bin/no-such-agent");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_RUN".into(), root.path().display().to_string());
        vars.insert("SPIRA_AGENT".into(), absent.display().to_string());
        vars.insert(
            "SPIRA_TOML".into(),
            spec_over(root.path(), &builder_names(None)),
        );
        let (cap, seam, sink) = (
            Capture(Default::default()),
            Seams(Default::default()),
            Loud::default(),
        );
        let rc = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &seam,
            &sink,
            &cap,
            "",
            |r| {
                r.mode = Mode::Claim;
                r.rune.labels = r.conf.s("SPIRA_SCOPE_LABEL");
                r.main()
            },
        );
        assert_eq!(rc, 1);
        assert!(cap.0.lock().unwrap().is_empty(), "the launcher ran");
        assert!(
            seam.0.lock().unwrap().is_empty(),
            "a claim was made: {:?}",
            seam.0.lock().unwrap()
        );
        let lines = sink.0.lock().unwrap().join("\n");
        assert!(lines.contains(&absent.display().to_string()), "{lines}");
        let recorded = spira_config::start_refusal::read_all(root.path());
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        assert_eq!(recorded[0].kind, spira_config::start_refusal::Kind::Agent);
        assert_eq!(recorded[0].input, absent.display().to_string());
        assert!(lines.contains(&recorded[0].text), "{lines}");
    }

    struct Checkpointed {
        id: &'static str,
        persona: String,
        worktree: String,
    }
    impl Exec for Checkpointed {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" && args.first().map(String::as_str) == Some("fact") {
                let session = crate::checkpoint::SessionFact {
                    id: self.id.into(),
                    rune: "builder".into(),
                    persona: self.persona.clone(),
                    worktree: self.worktree.clone(),
                };
                return Out::ok(serde_json::json!([
                    {"event_type": spira_config::fact_kind::SESSION.as_str(), "new_value": session.cause(), "actor": "d", "created_at": "2001-09-09T01:46:40Z"},
                    {"event_type": spira_config::fact_kind::CHECKPOINTED.as_str(), "new_value": "1000000100", "actor": "d", "created_at": "2001-09-09T01:48:20Z"},
                ]).to_string());
            }
            Out::ok("")
        }
    }

    #[test_id(t9sgycf)]
    #[test]
    fn a_world_stop_resumes_from_a_transcript_in_the_runes_configured_directory() {
        let root = testkit::TempDir::new("dwarf-signin-resume");
        let dir = signed_in_dir(root.path());
        let id = "0b9d6f3a-1c2e-4f5a-8b7c-9d0e1f2a3b4c";
        std::fs::create_dir_all(dir.join("projects/x")).unwrap();
        std::fs::write(dir.join(format!("projects/x/{id}.jsonl")), "").unwrap();
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert(
            "SPIRA_TOML".into(),
            spec_over(root.path(), &builder_names(Some(&dir))),
        );
        let exec = Checkpointed {
            id,
            persona: crate::checkpoint::persona_hash(b""),
            worktree: "w".into(),
        };
        let task = root.path().join("task.md");
        let args = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &exec,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &NoLaunch,
            "",
            |r| {
                r.resolve_sign_in().unwrap();
                r.checkpoint_args(root.path(), &task)
            },
        );
        assert_eq!(args, vec!["--resume".to_string(), id.to_string()]);
    }

    /// Every command the launch ran. It answers a world bring-up as a real one would, so a launch
    /// that still asks for one gets as far as handing its variables to the model.
    #[derive(Default)]
    struct Ran(Mutex<Vec<String>>);
    impl Exec for Ran {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            self.0
                .lock()
                .unwrap()
                .push(format!("{prog} {}", args.join(" ")));
            if args.starts_with(&["world".to_string(), "up".to_string()]) {
                let config = Path::new(&args[2]).join("config");
                std::fs::create_dir_all(&config).unwrap();
                std::fs::write(
                    config.join("sim.env"),
                    "SPIRA_LC_SOCKET=w/lc.sock\nSPIRA_TOML=w/config/sim.toml\n",
                )
                .unwrap();
            }
            Out::ok("")
        }
    }

    #[test_id(t00m3x8)]
    #[test]
    fn a_pilgrim_session_starts_no_world_and_is_told_of_none() {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-pilgrim-real");
        let w = work.path().to_path_buf();
        let release = w.join("release");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        testkit::write_exe(release.join("bin/sim"), "#!/bin/sh\n");
        let _env = testkit::env(&[(spira_config::RELEASE_ENV, Some(release.to_str().unwrap()))]);
        let (ran, cap) = (Ran::default(), Capture(Default::default()));
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &ran,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &cap,
            "",
            |r| {
                r.rune = Rune::from_vars("pilgrim", &Default::default());
                r.conf.run = w.join("run");
                r.s.logf = Some(w.join("log"));
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.session(&w).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let record = std::fs::read_dir(w.join("run/pilgrimage"))
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect::<String>();
        assert!(record.contains("walk_started"), "{record}");
        let envs = cap.0.lock().unwrap();
        assert_eq!(envs.len(), 1);
        let worlds: Vec<String> = ran
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.contains("world up") || c.contains("world down"))
            .cloned()
            .collect();
        let told: Vec<&String> = envs[0]
            .keys()
            .filter(|k| k.starts_with("PILGRIM_"))
            .collect();
        assert!(
            worlds.is_empty() && told.is_empty(),
            "ran {worlds:?}; told {told:?}"
        );
    }

    #[derive(Clone, Default)]
    struct Told(std::sync::Arc<Mutex<Vec<String>>>);
    impl crate::session_feed::Outlet for Told {
        fn publish(&self, _: &str, payload: &serde_json::Value) {
            self.0
                .lock()
                .unwrap()
                .push(payload["state"].as_str().unwrap_or_default().to_string());
        }
        fn clear(&self, _: &str) {}
    }

    /// What the feed had said by the time the site's server was released.
    struct ToldAtRelease(Told, Mutex<Vec<String>>);
    impl Exec for ToldAtRelease {
        fn exec(&self, _: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if args.starts_with(&["mcp".to_string(), "remove".to_string()]) {
                *self.1.lock().unwrap() = self.0 .0.lock().unwrap().clone();
            }
            Out::ok("")
        }
    }

    #[test_id(tqtwbfz)]
    #[test]
    fn a_pilgrim_session_is_published_ended_before_its_site_is_released() {
        let told = Told::default();
        let exec = ToldAtRelease(told.clone(), Default::default());
        let cap = Capture(Default::default());
        let outlet = told.clone();
        let feed =
            crate::session_feed::SessionFeed::new("sp-x", "pilgrim", 300, |_| Box::new(outlet));
        walk_a_site("walker@test", &exec, &cap, |s| {
            s.feed = Some(std::sync::Arc::new(feed))
        })
        .unwrap();
        assert_eq!(*exec.1.lock().unwrap(), ["started", "ended"]);
    }

    /// One ordered record of what a pilgrim launch ran: the sign-in calls and the session.
    #[derive(Default)]
    struct Walk(Mutex<Vec<String>>);
    impl Exec for Walk {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            let (dir, args) = match args.split_first() {
                Some((first, rest)) if prog == "env" && first.starts_with("CLAUDE_CONFIG_DIR=") => {
                    (format!(" {first}"), rest)
                }
                _ => (String::new(), args),
            };
            let prog = if prog == "env"
                && !dir.is_empty()
                && !args.is_empty()
                && !args[0].starts_with("SPIRA_")
            {
                args[0].as_str()
            } else {
                prog
            };
            let args = if prog != "env" && !dir.is_empty() {
                &args[1..]
            } else {
                args
            };
            if args.first().is_some_and(|a| a == "mcp") {
                self.0
                    .lock()
                    .unwrap()
                    .push(format!("{prog} {}{dir}", args[..2].join(" ")));
            } else if prog == "env" {
                self.0.lock().unwrap().push(format!("sign-in{dir}"));
            }
            Out::ok("")
        }
    }
    impl Launcher for Walk {
        fn run(&self, spec: &SessionSpec, _: &Stop) -> i32 {
            let tools = spec
                .args
                .iter()
                .position(|a| a == "--allowedTools")
                .map(|i| spec.args[i + 1].clone())
                .unwrap_or_default();
            let dir = spec
                .env
                .get("CLAUDE_CONFIG_DIR")
                .map(|d| format!(" CLAUDE_CONFIG_DIR={d}"))
                .unwrap_or_default();
            let servers = spec
                .args
                .iter()
                .position(|a| a == "--mcp-config")
                .map(|i| format!(" mcp-config={}", spec.args[i + 1]))
                .unwrap_or_default();
            self.0
                .lock()
                .unwrap()
                .push(format!("launch {tools}{dir}{servers}"));
            0
        }
    }

    fn walk_of_a_site(account: &str) -> (Result<(), String>, Vec<String>) {
        let walk = Walk::default();
        let res = walk_a_site(account, &walk, &walk, |_| {});
        let calls = walk.0.lock().unwrap().clone();
        (res, calls)
    }

    /// A pilgrim session on a bead of the repository `shop`, which names a site.
    fn walk_a_site(
        account: &str,
        exec: &dyn Exec,
        launcher: &dyn Launcher,
        prepare: impl FnOnce(&mut State),
    ) -> Result<(), String> {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-pilgrim-signin");
        let w = work.path().to_path_buf();
        let release = w.join("release");
        std::fs::create_dir_all(release.join("bin")).unwrap();
        testkit::write_exe(release.join("bin/pilgrim-login"), "#!/bin/sh\n");
        let _env = testkit::env(&[(spira_config::RELEASE_ENV, Some(release.to_str().unwrap()))]);
        let mut vars = super::complete_vars();
        for (k, v) in [
            ("SPIRA_REPO", "shared"),
            ("SPIRA_AGENT", "agent-x"),
            ("SPIRA_PILGRIM_MCP_SERVERS", "shop=https://shop.test/mcp"),
            ("SPIRA_PILGRIM_ACCOUNT", account),
            ("SPIRA_IDENTITY_LOGIN_HOST", "h.test"),
            ("SPIRA_IDENTITY_LOGIN_CMD", "mint"),
            ("SPIRA_IDENTITY_LOGIN_URL", "https://id.test/lc/"),
        ] {
            vars.insert(k.into(), v.into());
        }
        let cwd = std::env::current_dir().unwrap();
        let res = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            exec,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            launcher,
            "",
            |r| {
                r.rune = Rune::from_vars("pilgrim", &Default::default());
                r.conf.run = w.join("run");
                r.s.repo_name = "shop".into();
                prepare(&mut r.s);
                r.s.logf = Some(w.join("log"));
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.session(&w).map_err(|a| format!("{a:?}"))
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res
    }

    #[test_id(tooepee)]
    #[test]
    fn a_pilgrim_walking_a_site_launches_signed_in_with_its_tools_and_is_released() {
        let (res, calls) = walk_of_a_site("walker@test");
        res.unwrap();
        let launch = calls
            .iter()
            .find(|c| c.starts_with("launch "))
            .expect("launched");
        assert!(launch.contains(",mcp__shop "), "{launch}");
        let (_, servers) = launch.split_once(" mcp-config=").expect("named");
        let servers: serde_json::Value = serde_json::from_str(servers).unwrap();
        assert_eq!(servers["mcpServers"]["shop"]["type"], "http", "{launch}");
        let order: Vec<&str> = calls
            .iter()
            .map(|c| {
                if c.starts_with("launch ") {
                    "launch"
                } else {
                    c
                }
            })
            .collect();
        assert_eq!(
            order,
            ["agent-x mcp add", "sign-in", "launch", "agent-x mcp remove"]
        );
    }

    #[test_id(t77b7ge)]
    #[test]
    fn a_pilgrim_with_a_named_config_dir_attaches_signs_in_launches_and_releases_on_it() {
        let root = testkit::TempDir::new("dwarf-pilgrim-dir");
        let dir = signed_in_dir(root.path());
        let walk = Walk::default();
        walk_a_site("walker@test", &walk, &walk, |s| {
            s.claude_config_dir = Some(dir.clone())
        })
        .unwrap();
        let pair = format!(" CLAUDE_CONFIG_DIR={}", dir.display());
        let calls = walk.0.lock().unwrap().clone();
        let order: Vec<String> = calls
            .iter()
            .map(|c| {
                if c.starts_with("launch ") {
                    format!("launch{pair}")
                } else {
                    c.clone()
                }
            })
            .collect();
        assert_eq!(
            order,
            [
                format!("agent-x mcp add{pair}"),
                format!("sign-in{pair}"),
                format!("launch{pair}"),
                format!("agent-x mcp remove{pair}")
            ]
        );
        assert!(
            calls[2].contains(&pair) && calls[2].contains(",mcp__shop"),
            "{calls:?}"
        );
    }

    #[test_id(ta75kgd)]
    #[test]
    fn a_pilgrim_with_unset_sign_in_config_is_a_harness_red_and_launches_nothing() {
        let (res, calls) = walk_of_a_site("");
        let e = res.unwrap_err();
        assert!(
            e.starts_with("Harness(") && e.contains("spira.pilgrim_account"),
            "{e}"
        );
        assert!(calls.is_empty(), "{calls:?}");
    }

    #[test_id(tsrptjf)]
    #[test]
    fn a_pilgrim_whose_wall_is_spent_launches_nothing_and_releases_its_site() {
        let walk = Walk::default();
        let e =
            walk_a_site("walker@test", &walk, &walk, |s| s.wall_deadline = Some(0)).unwrap_err();
        assert!(e.starts_with("Die("), "{e}");
        assert_eq!(
            *walk.0.lock().unwrap(),
            ["agent-x mcp add", "sign-in", "agent-x mcp remove"]
        );
    }

    #[test_id(tpl1fti)]
    #[test]
    fn the_env_the_session_port_receives_carries_the_forge_fences_and_no_token() {
        let _otel = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-fences-spec");
        let w = work.path().to_path_buf();
        let cap = Capture(Default::default());
        let mut vars = super::super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let cwd = std::env::current_dir().unwrap();
        let (res, gh) = with_run_launching(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &Mute::default(),
            &cap,
            "",
            |r| {
                r.s.logf = Some(w.join("log"));
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.d.env.set("GH_TOKEN", "secret");
                r.d.env.set("GITHUB_TOKEN", "secret");
                r.conf.run = w.join("run");
                (
                    r.session(&w).map_err(|a| format!("{a:?}")),
                    r.run_dir().join("dwarf-empty-gh"),
                )
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        res.unwrap();
        let envs = cap.0.lock().unwrap();
        let env = &envs[0];
        assert_eq!(
            env.get("GH_CONFIG_DIR").map(String::as_str),
            Some(gh.to_str().unwrap())
        );
        assert!(
            env.get("GIT_SSH_COMMAND")
                .is_some_and(|v| v.contains("no SSH credentials")),
            "{env:?}"
        );
        assert_eq!(
            env.get("GIT_ASKPASS").map(String::as_str),
            Some(system_paths::BIN_FALSE)
        );
        assert_eq!(
            env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
        assert!(!env.contains_key("GH_TOKEN") && !env.contains_key("GITHUB_TOKEN"));
    }

    const REFUSED: &str = "The work is finished and checked, but work submit refuses: spira-lc content: cannot tell\nmore";
    const T0: i64 = 1_700_000_000;

    #[test_id(tkuu7yj)]
    #[test]
    fn a_no_progress_end_on_a_refused_submit_is_reported() {
        let lines = refused_submit("sp-a", T0, "", REFUSED);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("SUBMIT REFUSED sp-a: The work is finished and checked, but work submit refuses: spira-lc content: cannot tell"), "{lines:?}");
        assert!(!lines[0].contains("more"), "the first line only: {lines:?}");
    }

    #[test_id(tbdfyme)]
    #[test]
    fn a_no_progress_end_for_any_other_reason_says_nothing() {
        assert!(refused_submit("sp-a", T0, "", "I could not decide how to split this").is_empty());
    }

    #[test_id(tk1klkf)]
    #[test]
    fn the_refused_submit_log_keeps_only_the_lines_inside_the_window() {
        let dir = testkit::TempDir::new("dwarf-refused-window");
        let log = dir.path().join("log");
        std::fs::write(
            &log,
            "2026-01-01T00:00:00Z old\n2026-01-01T00:10:00Z held\n",
        )
        .unwrap();
        let kept = crate::teardown::remember_within(
            &log,
            "2026-01-01T00:05:00Z",
            "2026-01-01T00:12:00Z new",
        )
        .unwrap();
        assert_eq!(
            kept,
            "2026-01-01T00:10:00Z held\n2026-01-01T00:12:00Z new\n"
        );
        assert_eq!(std::fs::read_to_string(&log).unwrap(), kept);
    }

    struct CountingBd(Mutex<Vec<String>>);
    impl Bd for CountingBd {
        fn bd(&self, a: &[String]) -> Out {
            self.0.lock().unwrap().push(a.join(" "));
            Out::ok(r#"[{"id":"sp-x"}]"#)
        }
    }

    struct AskBd;
    impl Bd for AskBd {
        fn bd(&self, a: &[String]) -> Out {
            match a.first().map(String::as_str) {
                Some("show") => Out::ok(
                    r#"[{"id":"sp-x","dependencies":[{"issue_id":"sp-x","depends_on_id":"sp-ask","type":"blocks"}]}]"#,
                ),
                Some("list") if a.join(" ") == "list --all --limit 0 --id sp-ask --json" => {
                    Out::ok(
                        r#"[{"id":"sp-ask","status":"open","labels":["fixture-ask"],"title":"decide"}]"#,
                    )
                }
                _ => Out::ok("[]"),
            }
        }
    }

    #[test_id(t9v2wkr)]
    #[test]
    fn the_teardown_reads_the_blocks_targets_in_one_list() {
        let seam = Seams(Default::default());
        let blocked = with_run(&AskBd, &seam, Dirty(vec![]), "", |r| {
            r.conf = Conf::new(
                &Snapshot {
                    vars: {
                        let mut v = super::super::complete_vars();
                        v.insert("SPIRA_ASK_LABEL".into(), "fixture-ask".into());
                        v
                    },
                    ..Default::default()
                },
                Path::new("h/spira"),
            );
            r.ask_blocked("sp-x")
        });
        assert!(blocked);
    }

    struct Notes(Mutex<Vec<Vec<String>>>);
    impl Bd for Notes {
        fn bd(&self, a: &[String]) -> Out {
            self.0.lock().unwrap().push(a.to_vec());
            Out::ok("[]")
        }
    }

    #[test_id(tmhbe3v)]
    #[test]
    fn a_session_sent_back_after_submit_leaves_one_note_and_releases_and_charges_nothing() {
        let (seam, bd) = (Seams(Default::default()), Notes(Default::default()));
        let rc = with_run(&bd, &seam, Dirty(vec![]), "", |r| {
            r.stop.mark_sent_back("REWORK suites-failed");
            r.teardown(0)
        });
        assert_eq!(rc, 0);
        let notes: Vec<_> =
            bd.0.lock()
                .unwrap()
                .iter()
                .filter(|a| a[0] == "note")
                .cloned()
                .collect();
        assert_eq!(notes.len(), 1);
        assert!(notes[0][2].starts_with("Session stopped: this bead was sent back (REWORK suites-failed) after `work submit`"), "{:?}", notes[0]);
        let calls: Vec<String> = seam
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(f, _)| f.clone())
            .collect();
        for f in [
            "release_own_claim",
            "bump_requeue",
            "thrash_streak_bump",
            "bump_lapsed",
        ] {
            assert!(
                !calls.iter().any(|c| c == f),
                "{f} must not run for a send-back: {calls:?}"
            );
        }
    }

    struct Calls(Mutex<Vec<(String, Vec<String>, String)>>);
    impl Exec for Calls {
        fn exec(
            &self,
            prog: &str,
            args: &[String],
            stdin: Option<Vec<u8>>,
            _: Option<&Path>,
        ) -> Out {
            self.0.lock().unwrap().push((
                prog.into(),
                args.to_vec(),
                String::from_utf8_lossy(&stdin.unwrap_or_default()).into_owned(),
            ));
            if prog == "spira-lc" && args.first().map(String::as_str) == Some("show") {
                return Out::ok(r#"{"bead":{"bead_id":"sp-a","state":"WORKING"}}"#);
            }
            Out::ok("")
        }
    }

    struct FenceRed {
        lc: Mutex<Vec<Vec<String>>>,
        fact_fails: bool,
        fence_rc: i32,
        fence_out: String,
    }
    impl Exec for FenceRed {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" {
                if args[0] == "show" {
                    return Out::ok(format!(
                        r#"{{"bead":{{"bead_id":"{}","state":"SUBMITTED"}}}}"#,
                        args[1]
                    ));
                }
                self.lc.lock().unwrap().push(args.to_vec());
                if args[0] == "fact" && args[1] == "add" && self.fact_fails {
                    return Out {
                        code: 1,
                        stdout: String::new(),
                        stderr: "store locked\nsecond line".into(),
                    };
                }
                return Out::ok("");
            }
            if args.iter().any(|a| a == "spira/build-fence.sh") {
                return Out {
                    code: self.fence_rc,
                    stdout: self.fence_out.clone(),
                    stderr: String::new(),
                };
            }
            Out::ok("")
        }
    }
    struct CleanGit;
    impl Git for CleanGit {
        fn git(&self, _: &Path, args: &[&str]) -> Out {
            match args[0] {
                "log" => Out::ok("sp-a — the work\n"),
                "rev-parse" => Out::ok("abc123\n"),
                _ => Out::ok(""),
            }
        }
    }

    /// Runs the fast tier's `gate lint-run` step in process on `work`, with fakes for the programs
    /// it starts; every other step passes.
    struct LintStep {
        work: PathBuf,
        env: Vec<(String, String)>,
    }
    impl Exec for LintStep {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" && args[0] == "show" {
                return Out::ok(format!(
                    r#"{{"bead":{{"bead_id":"{}","state":"SUBMITTED"}}}}"#,
                    args[1]
                ));
            }
            match args.windows(2).position(|w| w == ["gate", "lint-run"]) {
                Some(at) => {
                    let (code, stdout) =
                        gate::lint_run::run(&args[at + 2..], &self.work, &self.env);
                    Out {
                        code,
                        stdout,
                        stderr: String::new(),
                    }
                }
                None => Out::ok(""),
            }
        }
    }

    #[test_id(tokidmb)]
    #[test]
    fn the_teardown_reds_a_tip_that_orphans_another_beads_registry_row_as_the_gate_would() {
        let dir = testkit::TempDir::new("dwarf-fast-tier-orphan");
        let work = dir.path().join("work");
        let w = |rel: &str, body: &str| {
            let p = work.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        let root = spira_config::resolve::checkout_root_for_process().unwrap();
        for rel in ["gate.steps", "spira/lint-staged.sh"] {
            w(rel, &std::fs::read_to_string(root.join(rel)).unwrap());
        }
        w("spira/build-fence.sh", "");
        w("spira/testlib/complete.toml", "");
        w("c/src/lib.rs", "fn the_test_is_gone() {}\n");
        let bin = dir.path().join("fakebin");
        std::fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(
            bin.join("release"),
            "#!/bin/bash\n[ \"$1\" = config-stage ] && echo \"$SPIRA_TOML\"\n",
        );
        std::fs::create_dir_all(dir.path().join("release/bin")).unwrap();
        testkit::write_exe(
            dir.path().join("release/bin/test-registry"),
            "#!/bin/bash\nprintf 'disabled\\ttest:t0cdpux\\tsp-other\\t-\\n'\n",
        );
        testkit::write_exe(
            bin.join("spira-lint"),
            concat!(
                "#!/bin/bash\necho \"$*\" > argv\n",
                "while [ $# -gt 0 ]; do case $1 in --deny-list) deny=$2;; --gate-bead) bead=$2;; esac; shift; done\n",
                "read -r state id owner _ < \"$deny\"\n",
                "[ \"$owner\" = \"$bead\" ] && exit 0\n",
                "echo \"test-id-row-orphan: c/src/lib.rs: $id is $state on $owner and no test carries it any more\"; exit 1\n",
            ),
        );
        let env = vec![
            (
                "PATH".to_string(),
                format!("{}:{}", bin.display(), system_paths::SYSTEM_PATH_MIN),
            ),
            (
                "SPIRA_RELEASE".to_string(),
                dir.path().join("release").display().to_string(),
            ),
        ];
        let exec = LintStep {
            work: work.clone(),
            env,
        };
        let mut vars = crate::tests::complete_vars();
        vars.insert(
            "SPIRA_RUN".into(),
            dir.path().join("run").display().to_string(),
        );
        let (seam, notes) = (Seams(Default::default()), Notes(Default::default()));
        {
            let _cwd_owner = OTEL.lock().unwrap_or_else(|e| e.into_inner());
            let cwd = std::env::current_dir().unwrap();
            with_run_launching(
                vars,
                &notes,
                CleanGit,
                &exec,
                &|| 0,
                &seam,
                &Mute::default(),
                &NoLaunch,
                "",
                |r| {
                    r.s.bead = "sp-a".into();
                    r.s.work = Some(work.clone());
                    r.s.repo = work.clone();
                    r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                    r.teardown(0);
                },
            );
            std::env::set_current_dir(cwd).unwrap();
        }
        let argv = std::fs::read_to_string(work.join("argv")).unwrap();
        assert!(
            argv.starts_with("--deny-list ") && argv.contains(" --gate-bead sp-a "),
            "{argv}"
        );
        let reopen = seam
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|(f, _)| f == "bead_reopen")
            .map(|(_, a)| a.join("\n"))
            .unwrap_or_default();
        assert!(
            reopen.contains("fast-tier-red")
                && reopen.contains("test:t0cdpux is disabled on sp-other"),
            "{reopen}"
        );
    }

    /// The reopen the teardown of a submitted session makes when its fast tier fails with a long output.
    fn fast_tier_red_reopen(
        fact_fails: bool,
        fence_rc: i32,
    ) -> (
        String,
        Vec<Vec<String>>,
        std::path::PathBuf,
        String,
        testkit::TempDir,
    ) {
        let dir = testkit::TempDir::new("dwarf-fast-tier-keep");
        let work = dir.path().join("work");
        std::fs::create_dir_all(work.join("spira")).unwrap();
        std::fs::write(work.join("spira/build-fence.sh"), "").unwrap();
        let mut vars = super::complete_vars();
        vars.insert(
            "SPIRA_RUN".into(),
            dir.path().join("run").display().to_string(),
        );
        vars.insert("SPIRA_SENDBACK_KEEP_DAYS".into(), "11".into());
        let fence_out: String = (0..2000).map(|i| format!("line {i}\n")).collect();
        let (seam, exec) = (
            Seams(Default::default()),
            FenceRed {
                lc: Default::default(),
                fact_fails,
                fence_rc,
                fence_out: fence_out.clone(),
            },
        );
        let notes = Notes(Default::default());
        {
            // The teardown moves the process into `work`, which this test then deletes.
            let _cwd_owner = OTEL.lock().unwrap_or_else(|e| e.into_inner());
            let cwd = std::env::current_dir().unwrap();
            with_run_launching(
                vars,
                &notes,
                CleanGit,
                &exec,
                &|| 0,
                &seam,
                &Mute::default(),
                &NoLaunch,
                "",
                |r| {
                    r.s.bead = "sp-a".into();
                    r.s.work = Some(work.clone());
                    r.s.repo = work.clone();
                    r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                    r.teardown(0);
                },
            );
            std::env::set_current_dir(cwd).unwrap();
        }
        let note = notes
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a[0] == "note")
            .map(|a| a[2].clone())
            .collect::<Vec<_>>()
            .join("\n");
        let reopen = seam
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|(f, _)| f == "bead_reopen")
            .map(|(_, a)| a.join("\n"))
            .unwrap_or_default()
            + &note;
        let lc = exec.lc.lock().unwrap().clone();
        let text = format!("spira/build-fence.sh failed (rc=1):\n{fence_out}");
        let text = if fence_rc == 1 {
            text
        } else {
            format!("spira/build-fence.sh killed by SIGKILL (rc={fence_rc}) before it judged the branch:\n{fence_out}")
        };
        (reopen, lc, dir.path().join("run/sendback-logs"), text, dir)
    }

    #[test_id(tr6e7iy)]
    #[test]
    fn a_fast_tier_red_keeps_the_whole_output_references_it_and_names_it_in_the_reopen_note() {
        let (reopen, lc, logs, text, _dir) = fast_tier_red_reopen(false, 1);
        let entry = std::fs::read_dir(&logs)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .into_string()
            .unwrap();
        assert_eq!(
            std::fs::read(logs.join(&entry).join("fast-tier.out")).unwrap(),
            text.as_bytes()
        );
        let want: Vec<String> = [
            "fact",
            "add",
            "sp-a",
            "--kind",
            "send-back-logs",
            "--actor",
            "fast-tier",
            "--cause",
            &entry,
        ]
        .map(String::from)
        .to_vec();
        assert!(lc.contains(&want), "{lc:?}");
        assert!(
            reopen.contains(&format!("work logs {entry} fast-tier.out")),
            "{reopen}"
        );
    }

    #[test_id(ttqshpm)]
    #[test]
    fn a_fast_tier_red_whose_output_cannot_be_referenced_still_reopens_and_says_so() {
        let (reopen, _, _, _, _dir) = fast_tier_red_reopen(true, 1);
        assert!(reopen.contains("fast-tier-red"), "{reopen}");
        assert!(reopen.contains("full output not kept: "), "{reopen}");
    }

    #[test_id(t0gq9ur)]
    #[test]
    fn a_fast_tier_step_killed_before_it_judged_is_kept_and_named_in_the_certification_note() {
        let (notes, _, logs, text, _dir) = fast_tier_red_reopen(false, 137);
        let entry = std::fs::read_dir(&logs)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .into_string()
            .unwrap();
        assert_eq!(
            std::fs::read(logs.join(&entry).join("fast-tier.out")).unwrap(),
            text.as_bytes()
        );
        assert!(
            notes.contains("certification judges it")
                && notes.contains(&format!("work logs {entry} fast-tier.out")),
            "{notes}"
        );
    }

    /// A stacked base whose merge fails; the prerequisite's commit is there unless `missing`.
    struct Unmergeable {
        missing: bool,
    }
    impl Git for Unmergeable {
        fn git(&self, _: &Path, args: &[&str]) -> Out {
            let refused = args.contains(&"merge-tree") || (args[0] == "cat-file" && self.missing);
            Out {
                code: i32::from(refused),
                stdout: "landing-tip\n".into(),
                stderr: String::new(),
            }
        }
    }

    struct Refusals {
        waits: Vec<spira_config::stack_conflict::Wait>,
        calls: Vec<(String, Vec<String>, String)>,
        notes: Vec<Vec<String>>,
        ledger: String,
    }

    /// Claims of each of `items`, in order, all stacked on sp-pre, over one run directory.
    fn refused_claims(items: &[&str], missing: bool) -> Refusals {
        let dir = testkit::TempDir::new("dwarf-stack-wait");
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert("SPIRA_RAPID_RECUR_THRESHOLD".into(), "3".into());
        let ledger = dir.path().join("dwarf-ledger.log");
        let (seam, exec) = (Seams(Default::default()), Calls(Default::default()));
        let notes = Notes(Default::default());
        for item in items {
            with_run_launching(
                vars.clone(),
                &notes,
                Unmergeable { missing },
                &exec,
                &|| 0,
                &seam,
                &Mute::default(),
                &NoLaunch,
                "",
                |r| {
                    r.ledger = Ledger {
                        path: ledger.clone(),
                        dry: false,
                    };
                    r.s.bead = item.to_string();
                    r.s.repo = dir.path().to_path_buf();
                    r.s.stack = [("sp-pre".to_string(), "tip1".to_string())].into();
                    assert_eq!(r.build_claim_base(item, "local/main", "t"), Err(0));
                },
            );
        }
        let calls = std::mem::take(&mut *exec.0.lock().unwrap());
        let notes = std::mem::take(&mut *notes.0.lock().unwrap());
        Refusals {
            waits: spira_config::stack_conflict::waits(dir.path()),
            calls,
            notes,
            ledger: std::fs::read_to_string(&ledger).unwrap(),
        }
    }

    fn lc_verbs<'a>(got: &'a Refusals, verb: &str) -> Vec<&'a Vec<String>> {
        got.calls
            .iter()
            .filter(|(p, a, _)| p == "spira-lc" && a.first().map(String::as_str) == Some(verb))
            .map(|(_, a, _)| a)
            .collect()
    }

    #[test_id(tgl15fq)]
    #[test]
    fn a_conflicting_stack_records_what_it_waits_for_and_is_neither_counted_nor_asked_about() {
        let got = refused_claims(&["sp-a", "sp-a", "sp-a", "sp-a"], false);
        assert_eq!(got.waits.len(), 1);
        assert_eq!(
            got.waits[0].parties,
            [("sp-pre".to_string(), "tip1".to_string())].into()
        );
        assert_eq!(
            got.waits[0].cause,
            spira_config::stack_conflict::Cause::Conflict {
                landing_ref: "local/main".into(),
                landing_tip: "landing-tip".into(),
            }
        );
        assert!(lc_verbs(&got, "hold").is_empty(), "no ask hold");
        assert_eq!(lc_verbs(&got, "disposition").len(), 4);
        assert_eq!(
            &lc_verbs(&got, "disposition")[0][..3],
            ["disposition", "sp-a", "unbuilt"]
        );
        assert!(!got
            .calls
            .iter()
            .any(|(_, a, _)| a.contains(&"mail".to_string())));
        assert_eq!(got.ledger.matches(" status=stack-conflict ").count(), 4);
    }

    #[test_id(t1z9fjs)]
    #[test]
    fn a_missing_prerequisite_commit_is_told_apart_and_mailed_once_however_many_wait() {
        let got = refused_claims(&["sp-a", "sp-b", "sp-a"], true);
        assert_eq!(got.waits.len(), 1);
        assert_eq!(
            got.waits[0].cause,
            spira_config::stack_conflict::Cause::Missing
        );
        let mails: Vec<_> = got
            .calls
            .iter()
            .filter(|(p, a, _)| p == "env" && a.contains(&"mail".to_string()))
            .collect();
        assert_eq!(mails.len(), 1, "{mails:?}");
        assert!(mails[0].1.contains(&"concierge".to_string()));
        assert!(mails[0].2.contains("sp-pre") && mails[0].2.contains("tip1"));
        let notes: Vec<_> = got.notes.iter().filter(|a| a[0] == "note").collect();
        assert!(notes.iter().any(|a| a[1] == "sp-pre"));
        assert!(
            notes
                .iter()
                .all(|a| a[2].contains("missing") && !a[2].contains("conflict")),
            "{notes:?}"
        );
        assert!(lc_verbs(&got, "hold").is_empty(), "no ask hold");
        assert_eq!(got.ledger.matches(" status=stack-missing ").count(), 3);
    }

    const RED_WHY: &str =
        "session store did not come up (rc 1): bd init (server) failed: connection refused";

    fn red_start_after(prior: usize) -> (Vec<String>, Vec<Vec<String>>, String) {
        let dir = testkit::TempDir::new("dwarf-harness-red");
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert("SPIRA_RAPID_RECUR_THRESHOLD".into(), "3".into());
        let ledger = dir.path().join("dwarf-ledger.log");
        let line = "2026-11-18T09:38:46Z done pilgrim sp-a rc=1 status=harness-red wall_s=342 api_s=? turns=? in_tok=? cache_read_tok=? out_tok=? think_tok=? cost_usd=?\n";
        std::fs::write(&ledger, line.repeat(prior)).unwrap();
        let (seam, exec) = (Seams(Default::default()), Calls(Default::default()));
        let notes = Notes(Default::default());
        with_run_over(vars, &notes, Dirty(vec![]), &exec, &|| 0, &seam, "", |r| {
            r.ledger = Ledger {
                path: ledger.clone(),
                dry: false,
            };
            r.s.bead = "sp-a".into();
            r.s.harness_red = Some(RED_WHY.into());
            r.teardown(0);
        });
        let calls = exec.0.lock().unwrap();
        let mails = calls
            .iter()
            .filter(|(p, a, _)| p == "env" && a.contains(&"mail".to_string()))
            .map(|(_, a, body)| format!("{} || {body}", a.join(" ")))
            .collect();
        let holds = calls
            .iter()
            .filter(|(p, a, _)| p == "spira-lc" && a.first().map(String::as_str) == Some("hold"))
            .map(|(_, a, _)| a.clone())
            .collect();
        let notes = notes
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|a| a[0] == "note")
            .map(|a| a[2].clone())
            .collect::<Vec<_>>()
            .join("\n");
        (mails, holds, notes)
    }

    /// The run directory a builder session refused for capacity leaves, with its own directory or without.
    fn refused_builder_run(own: Option<&str>) -> testkit::TempDir {
        let dir = testkit::TempDir::new("dwarf-capacity-teardown");
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            dir.path().join("capacity-pause").display().to_string(),
        );
        let log = dir.path().join("sp-a.log");
        std::fs::write(
            saga::saga_path(&log),
            saga::make::opened() + &saga::make::account_refused(Some(4_102_444_800)),
        )
        .unwrap();
        let (seam, exec) = (Seams(Default::default()), Calls(Default::default()));
        let notes = Notes(Default::default());
        with_run_over(vars, &notes, Dirty(vec![]), &exec, &|| 0, &seam, "", |r| {
            r.ledger = Ledger {
                path: dir.path().join("dwarf-ledger.log"),
                dry: false,
            };
            r.s.bead = "sp-a".into();
            r.s.logf = Some(log.clone());
            r.s.claude_config_dir = own.map(PathBuf::from);
            r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
            r.teardown(0);
        });
        dir
    }

    #[test_id(tqjd35h)]
    #[test]
    fn a_refused_session_pauses_its_runes_own_account_and_a_default_one_pauses_the_default() {
        let own = refused_builder_run(Some("accounts/builder"));
        let spent = spira_config::claude_usage::read(own.path(), Path::new("accounts/builder"))
            .and_then(|r| r.five_hour)
            .expect("a used-up reading");
        assert_eq!((spent.util, spent.reset), (1.0, 4_102_444_800));
        assert!(
            !own.path().join("capacity-pause").exists()
                && !own.path().join("capacity-pause.d").exists(),
            "a listed sign-in is not paused: its reading says it is used up"
        );
        let default = refused_builder_run(None);
        assert!(default.path().join("capacity-pause").exists());
        assert!(!default.path().join("capacity-pause.d").exists());
    }

    /// A builder session on `entry` whose only output is `said`, torn down `times` over: the calls it made.
    fn sign_in_failed_runs(
        entry: &SignInEntry,
        said: &str,
        times: usize,
    ) -> (testkit::TempDir, Vec<(String, Vec<String>, String)>) {
        let dir = testkit::TempDir::new("dwarf-sign-in-failed");
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            dir.path().join("capacity-pause").display().to_string(),
        );
        let log = dir.path().join("sp-a.log");
        std::fs::write(
            saga::saga_path(&log),
            saga::make::opened() + &saga::make::said(said),
        )
        .unwrap();
        let (seam, exec) = (Seams(Default::default()), Calls(Default::default()));
        let notes = Notes(Default::default());
        for _ in 0..times {
            with_run_over(
                vars.clone(),
                &notes,
                Dirty(vec![]),
                &exec,
                &|| 0,
                &seam,
                "",
                |r| {
                    r.ledger = Ledger {
                        path: dir.path().join("dwarf-ledger.log"),
                        dry: false,
                    };
                    r.s.bead = "sp-a".into();
                    r.s.logf = Some(log.clone());
                    if entry.is_claude() {
                        r.s.claude_config_dir = Some(entry.path.clone());
                    } else {
                        r.s.tool_sign_in = Some(crate::restrict::SignIn {
                            dir: entry.path.clone(),
                            tool: Some((entry.tool.clone(), Default::default())),
                            pick_line: None,
                        });
                    }
                    r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                    r.teardown(0);
                },
            );
        }
        let calls = exec
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|(p, a, b)| (p.clone(), a.clone(), b.clone()))
            .collect();
        (dir, calls)
    }

    fn assert_sign_in_failure_is_free(entry: &SignInEntry, said: &str) {
        let (dir, calls) = sign_in_failed_runs(entry, said, 2);
        let default = dir.path().join("capacity-pause");
        let disposition = calls
            .iter()
            .filter(|(p, a, _)| p == "spira-lc" && a.get(2).map(String::as_str) == Some("signin"))
            .count();
        assert_eq!(disposition, 2, "each failed start is marked refundable");
        assert!(
            lifecycle::bead::DispositionStatus::from_str("signin").is_some(),
            "the string teardown sends is a disposition the machine takes"
        );
        let mails: Vec<_> = calls
            .iter()
            .filter(|(p, a, _)| p == "env" && a.contains(&"mail".to_string()))
            .collect();
        assert_eq!(mails.len(), 1, "one alert for two failed starts: {mails:?}");
        let alert = format!("{} || {}", mails[0].1.join(" "), mails[0].2);
        assert!(
            alert.contains(&entry.to_string())
                && alert.contains(&format!("dwarf capacity sign-in-clear {entry}")),
            "{alert}"
        );
        assert!(
            !calls
                .iter()
                .any(|(_, a, _)| a.iter().any(|x| x == "write-event")),
            "no attempt charged"
        );
        assert!(!crate::restrict::sign_in_open(
            "builder",
            entry,
            &default,
            i64::MAX / 2
        ));
        let other = SignInEntry {
            tool: entry.tool.clone(),
            path: "elsewhere".into(),
        };
        assert!(crate::restrict::sign_in_open(
            "builder", &other, &default, 0
        ));
        assert!(crate::signed_out::clear(&default, &entry.to_string()));
        assert!(crate::restrict::sign_in_open("builder", entry, &default, 0));
    }

    #[test_id(tqe0002)]
    #[test]
    fn a_tool_session_ended_by_its_used_up_quota_goes_straight_back_and_records_when_to_probe() {
        let entry = SignInEntry::parse("stand:accounts/home").unwrap();
        let dir = testkit::TempDir::new("dwarf-quota-ended");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert(
            "SPIRA_CAPACITY_PAUSE".into(),
            dir.path().join("capacity-pause").display().to_string(),
        );
        let log = dir.path().join("sp-a.log");
        std::fs::write(
            saga::saga_path(&log),
            saga::make::opened()
                + &saga::make::call("c", "Bash", serde_json::json!({}))
                + &saga::make::said("Individual quota reached. Resets in 1h30m."),
        )
        .unwrap();
        let (seam, exec) = (Seams(Default::default()), Calls(Default::default()));
        let notes = Notes(Default::default());
        with_run_over(
            vars,
            &notes,
            Dirty(vec![]),
            &exec,
            &|| 1_000,
            &seam,
            "",
            |r| {
                r.ledger = Ledger {
                    path: dir.path().join("dwarf-ledger.log"),
                    dry: false,
                };
                r.s.bead = "sp-a".into();
                r.s.logf = Some(log.clone());
                r.s.tool_sign_in = Some(crate::restrict::SignIn {
                    dir: entry.path.clone(),
                    tool: Some((entry.tool.clone(), Default::default())),
                    pick_line: None,
                });
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
            },
        );
        let calls = exec.0.lock().unwrap();
        assert!(
            !calls.iter().any(|(p, a, _)| (p == "spira-lc"
                && a.first().map(String::as_str) == Some("hold"))
                || (p == "env" && a.contains(&"mail".to_string()))),
            "no snooze hold and no mail: {calls:?}"
        );
        let spent = spira_config::claude_usage::read(dir.path(), &entry.path)
            .and_then(|r| r.five_hour)
            .expect("a used-up reading");
        assert_eq!((spent.util, spent.reset), (1.0, 1_000 + 5_400));
        assert!(!dir.path().join("capacity-pause.d").exists());
    }

    #[test_id(tuq0004)]
    #[test]
    fn no_listed_sign_in_with_room_refuses_the_start_and_a_probe_after_the_reset_reopens_it() {
        let dir = testkit::TempDir::new("dwarf-none-can-carry");
        let entries: Vec<_> = ["claude:accounts/a", "quiet:quiet-home"]
            .iter()
            .map(|e| SignInEntry::parse(e).unwrap())
            .collect();
        let at = |now: i64| {
            crate::restrict::sign_in_checked(
                "builder",
                "",
                &entries,
                dir.path(),
                &dir.path().join("capacity-pause"),
                now,
                None,
                false,
                &crate::restrict::NoReaders,
                &crate::account_pick::TEST_PARAMS,
            )
        };
        let reset = 10_000;
        for e in &entries {
            spira_config::claude_usage::record_used_up(dir.path(), &e.path, reset, 1_000).unwrap();
        }
        let refused = at(2_000).expect_err("nothing has room").text;
        assert!(
            refused.contains("no sign-in can carry a builder"),
            "{refused}"
        );
        assert!(at(reset).is_ok(), "the reset has passed: a session probes");
        let room = |now: i64| {
            crate::restrict::sessions_room(
                "builder",
                "",
                &entries,
                dir.path(),
                &dir.path().join("capacity-pause"),
                now,
                &crate::restrict::NoReaders,
                &crate::account_pick::TEST_PARAMS,
            )
        };
        assert_eq!(room(2_000), Some(0), "the scheduler asks the same rule");
        assert_eq!(room(reset), Some(100), "a week at the default 1% a session");
    }

    #[test_id(tat0002)]
    #[test]
    fn two_sessions_starting_at_once_take_different_turns_and_the_turns_outlive_the_process() {
        let dir = testkit::TempDir::new("dwarf-turns");
        let run = dir.path();
        let entries: Vec<_> = ["claude:accounts/a", "claude:accounts/b"]
            .iter()
            .map(|e| SignInEntry::parse(e).unwrap())
            .collect();
        let pick = |me: u32| {
            crate::restrict::sign_in_taking(
                "builder",
                "",
                &entries,
                run,
                &run.join("capacity-pause"),
                0,
                None,
                false,
                &crate::restrict::NoReaders,
                &crate::account_pick::TEST_PARAMS,
                Some(me),
            )
            .unwrap_or_else(|e| panic!("{}", e.text))
            .unwrap()
        };
        // This process and init: two that are running.
        let (me, other) = (std::process::id(), 1);
        let first = pick(me);
        let second = pick(other);
        assert_ne!(first.dir, second.dir);
        let line = second.pick_line.unwrap();
        assert!(line.contains("(its turn)"), "{line}");
        assert_eq!(pick(me).dir, first.dir, "a pick again moves no turn");

        let give = |me, entry: &SignInEntry| {
            crate::account_turns::give(run, "builder", me, Some(&entry.to_string()))
        };
        give(me, &entries[1]);
        give(other, &entries[0]);
        // A new process reads the turns from the run directory: b has waited longest.
        assert_eq!(pick(me).dir, entries[1].path);
    }

    #[test_id(tsg5a2k)]
    #[test]
    fn the_only_listed_sign_in_being_out_refuses_the_start_and_names_the_clear_command() {
        let dir = testkit::TempDir::new("dwarf-sign-in-all-out");
        let default = dir.path().join("capacity-pause");
        let entry = SignInEntry {
            tool: spira_config::CLAUDE_TOOL.into(),
            path: "accounts/builder".into(),
        };
        assert!(crate::signed_out::set(&default, &entry, "t").unwrap());
        let refused = crate::restrict::sign_in_checked(
            "builder",
            "",
            std::slice::from_ref(&entry),
            dir.path(),
            &default,
            0,
            None,
            false,
            &crate::restrict::NoReaders,
            &crate::account_pick::TEST_PARAMS,
        )
        .expect_err("refused");
        assert!(
            refused.text.contains(&format!("sign-in-clear {entry}")),
            "{}",
            refused.text
        );
    }

    #[test_id(tsg1n0u)]
    #[test]
    fn an_agy_verification_prompt_takes_the_sign_in_out_of_rotation_for_free() {
        assert_sign_in_failure_is_free(
            &SignInEntry {
                tool: "agy".into(),
                path: "agy-home".into(),
            },
            "⚠ Verification Required\n[turn 1: end_turn]",
        );
    }

    #[test_id(tsg2l0g)]
    #[test]
    fn a_logged_out_claude_sign_in_goes_out_of_rotation_for_free() {
        assert_sign_in_failure_is_free(
            &SignInEntry {
                tool: spira_config::CLAUDE_TOOL.into(),
                path: "accounts/builder".into(),
            },
            "Not logged in · Please run /login",
        );
    }

    #[test_id(ton58d9)]
    #[test]
    fn a_third_harness_red_start_in_a_row_asks_the_concierge_once_and_holds_the_bead() {
        let (mails, holds, note) = red_start_after(2);
        assert_eq!(mails.len(), 1, "{mails:?}");
        assert!(
            mails[0].contains("--kind question")
                && mails[0].contains("--bead sp-a")
                && mails[0].contains("concierge"),
            "{mails:?}"
        );
        let subject = mails[0].split("--subject ").nth(1).unwrap();
        assert!(
            subject
                .split(" --kind")
                .next()
                .unwrap()
                .contains("bd init (server) failed"),
            "{mails:?}"
        );
        assert_eq!(holds.len(), 1, "{holds:?}");
        assert_eq!(&holds[0][..3], ["hold", "sp-a", "manual"]);
        assert!(
            holds[0][3].contains("harness-red streak 3")
                && holds[0][3].contains("bd init (server) failed"),
            "{holds:?}"
        );
        assert!(
            holds[0].windows(2).any(|w| w == ["--purpose", "sequence"]),
            "{holds:?}"
        );
        assert!(
            mails[0].contains("--default fix the harness fault named above, then lift the hold"),
            "{mails:?}"
        );
        let body = mails[0].split(" || ").nth(1).unwrap();
        assert!(
            body.contains(RED_WHY) && body.contains("3 times in a row"),
            "{body}"
        );
        assert!(note.contains("held"), "{note}");
    }

    #[test_id(t37vt77)]
    #[test]
    fn a_second_harness_red_start_only_releases() {
        let (mails, holds, note) = red_start_after(1);
        assert!(mails.is_empty() && holds.is_empty(), "{mails:?} {holds:?}");
        assert!(
            note.contains("this repeats until the harness config is fixed"),
            "{note}"
        );
    }

    const REFUSED_LINE: &str = "2026-11-18T09:38:46Z done builder sp-a rc=0 status=lease-refused wall_s=3 api_s=? turns=? in_tok=? cache_read_tok=? out_tok=? think_tok=? cost_usd=?\n";

    #[derive(Debug)]
    struct Refused {
        mails: usize,
        holds: Vec<Vec<String>>,
        bd: Vec<Vec<String>>,
        seam: Vec<(String, Vec<String>)>,
        log: Vec<String>,
        ledger: Vec<String>,
        rcs: Vec<i32>,
    }

    /// `runs` builder starts of sp-a, each ending at the build folder lease while a gate holds
    /// repo:spira's one allowed folder, over a ledger that begins as `prior`.
    fn lease_refused_runs(prior: &str, runs: usize) -> Refused {
        lease_refused_on(prior, runs, false)
    }

    /// [`lease_refused_runs`], or with `short` the refusal is the pool service's: no room on the
    /// disk and no folder leased.
    fn lease_refused_on(prior: &str, runs: usize, short: bool) -> Refused {
        use spira_config::build_dir as bd;
        let dir = testkit::TempDir::new("dwarf-lease-refused");
        let base = dir.path().join("builds");
        let _gate = (!short).then(|| {
            bd::lease_for(
                std::slice::from_ref(&base),
                "gate sp-g.1",
                "spira",
                1,
                bd::HolderKind::Hand,
            )
            .unwrap()
        });
        if short {
            let registry =
                spira_config::repos::Registry::new(None, &BTreeMap::new(), Path::new("x"));
            let limits = bd::pool::Limits {
                budget_bytes: 1 << 30,
                floor_pct: 10,
                registry: &registry,
            };
            let full = |_: &Path| {
                Some(bd::pool::Disk {
                    used: 99,
                    free: 1,
                    total: 100,
                })
            };
            let now = std::time::SystemTime::now();
            let bases = std::slice::from_ref(&base);
            bd::pool::sweep(bases, &limits, &|| false, now, &full, &|_| 0);
        }
        let toml = spira_config::process::fixture_toml(
            dir.path(),
            &[("SPIRA_DWARF_BUILD_FOLDERS_PER_REPO", "1")],
        );
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_TOML".into(), toml.display().to_string());
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert("SPIRA_DWARF_BUILD_BASE".into(), base.display().to_string());
        crate::tests::publish_shares(&base);
        vars.insert("SPIRA_RAPID_RECUR_THRESHOLD".into(), "3".into());
        let ledger = dir.path().join("dwarf-ledger.log");
        std::fs::write(&ledger, prior).unwrap();
        let (seam, exec) = (Seams(Default::default()), Calls(Default::default()));
        let (bd, sink) = (Notes(Default::default()), Mute::default());
        let mut rcs = Vec::new();
        let _env = testkit::env(&[(
            spira_config::process::TOML_ENV,
            Some(toml.to_str().unwrap()),
        )]);
        spira_config::process::with_fresh(|| {
            for _ in 0..runs {
                rcs.push(with_run_sink(
                    vars.clone(),
                    &bd,
                    Dirty(vec![]),
                    &exec,
                    &|| 0,
                    &seam,
                    &sink,
                    "",
                    |r| {
                        r.ledger = Ledger {
                            path: ledger.clone(),
                            dry: false,
                        };
                        r.s.bead = "sp-a".into();
                        r.s.repo_name = "spira".into();
                        r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                        let refused = r.lease_build_dir(dir.path());
                        let rc = r.work_ended(refused);
                        r.teardown(rc)
                    },
                ));
            }
        })
        .unwrap();
        let calls = exec.0.lock().unwrap();
        let lc = |verb: &str| {
            calls
                .iter()
                .filter(|(p, a, _)| p == "spira-lc" && a.first().map(String::as_str) == Some(verb))
                .map(|(_, a, _)| a.clone())
                .collect::<Vec<_>>()
        };
        let mails = calls
            .iter()
            .filter(|(p, a, _)| p == "env" && a.contains(&"mail".to_string()))
            .count();
        let holds = lc("hold");
        let bd = bd.0.lock().unwrap().clone();
        let seam = seam.0.lock().unwrap().clone();
        let log = sink.0.lock().unwrap().clone();
        let ledger = std::fs::read_to_string(&ledger)
            .unwrap()
            .lines()
            .map(String::from)
            .collect();
        Refused {
            mails,
            holds,
            bd,
            seam,
            log,
            ledger,
            rcs,
        }
    }

    const DEATH_AT: i64 = 1_796_700_742;
    const PRE_SESSION_LINE: &str = "2026-12-08T03:30:00Z done nordri sp-a rc=143 status=pre-session wall_s=? api_s=0 turns=0\n";

    struct Unverified(Seams);
    impl Seam for Unverified {
        fn call(&self, f: &str, a: &[String]) -> Out {
            let out = self.0.call(f, a);
            match f {
                "lc_bead_verified" => Out {
                    code: 1,
                    ..Default::default()
                },
                _ => out,
            }
        }
    }

    struct Died {
        ledger: Vec<String>,
        notes: Vec<String>,
        seam: Vec<(String, Vec<String>)>,
        parked: bool,
    }

    /// `runs` builder runs of sp-a that die before their session, started at `DEATH_AT - 20`,
    /// over a ledger that begins as `prior` and a release state directory `record` has filled.
    fn deaths_before_session<G>(prior: &str, runs: usize, record: impl FnOnce(&Path) -> G) -> Died {
        let dir = testkit::TempDir::new("dwarf-activation-stopped");
        let _record = record(&dir.path().join("release"));
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert("SPIRA_RAPID_RECUR_THRESHOLD".into(), "3".into());
        let ledger = dir.path().join("dwarf-ledger.log");
        std::fs::write(&ledger, prior).unwrap();
        let (seam, exec) = (
            Unverified(Seams(Default::default())),
            Calls(Default::default()),
        );
        let (bd, sink) = (Notes(Default::default()), Mute::default());
        for _ in 0..runs {
            with_run_sink(
                vars.clone(),
                &bd,
                Dirty(vec![]),
                &exec,
                &|| DEATH_AT,
                &seam,
                &sink,
                "",
                |r| {
                    r.t0 = DEATH_AT - 20;
                    r.ledger = Ledger {
                        path: ledger.clone(),
                        dry: false,
                    };
                    r.s.bead = "sp-a".into();
                    r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                    r.teardown(143)
                },
            );
        }
        let bd = bd.0.lock().unwrap().clone();
        let holds = exec
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|(p, a, _)| p == "spira-lc" && a.first().map(String::as_str) == Some("hold"));
        let seam = seam.0 .0.lock().unwrap().clone();
        Died {
            ledger: std::fs::read_to_string(&ledger)
                .unwrap()
                .lines()
                .map(String::from)
                .collect(),
            notes: bd
                .iter()
                .filter(|a| a[0] == "note")
                .map(|a| a[2].clone())
                .collect(),
            parked: holds || bd.iter().any(|a| a.iter().any(|w| w == "overseer")),
            seam,
        }
    }

    const SHA: &str = "9014d8ef7e56";

    fn assert_stopped_by_activation(got: &Died) {
        let last = got.ledger.last().unwrap();
        assert!(last.contains(" status=activation-stopped "), "{last}");
        assert!(
            got.seam
                .iter()
                .any(|(f, a)| f == "bump_requeue" && a == &["sp-a", "unjudged-activation"]),
            "{:?}",
            got.seam
        );
        assert!(got.seam.iter().any(|(f, _)| f == "release_own_claim"));
        assert_eq!(
            got.notes.last().map(String::as_str),
            Some(&*format!("Stopped by release activation {SHA} before its session started. Released, no attempt charged."))
        );
    }

    #[test_id(tqgx2m8)]
    #[test]
    fn a_run_that_dies_before_its_session_while_an_activation_ran_is_released_and_not_charged() {
        let got = deaths_before_session("", 1, |state| {
            std::fs::create_dir_all(state).unwrap();
            let at = DEATH_AT - 10;
            std::fs::write(
                state.join("activation-runs"),
                format!("start {} {SHA}\nend {}\n", at - 5, at + 5),
            )
            .unwrap();
        });
        assert_stopped_by_activation(&got);
    }

    #[test_id(t8fw4cz)]
    #[test]
    fn a_death_after_the_activations_unit_wait_ended_but_while_it_still_runs_is_not_charged() {
        let got = deaths_before_session("", 1, |state| {
            std::fs::create_dir_all(state).unwrap();
            std::fs::write(
                state.join("activation-spans"),
                format!("start {}\nend {}\n", DEATH_AT - 27, DEATH_AT - 5),
            )
            .unwrap();
            release::waiting::begin_run(state, SHA).expect("the run is recorded")
        });
        assert_stopped_by_activation(&got);
    }

    #[test_id(t5yhd6e)]
    #[test]
    fn four_runs_stopped_by_an_activation_leave_the_item_unparked() {
        let got = deaths_before_session("", 4, |state| {
            std::fs::create_dir_all(state).unwrap();
            std::fs::write(
                state.join("activation-runs"),
                format!("start {} {SHA}\nend {}\n", DEATH_AT - 100, DEATH_AT + 100),
            )
            .unwrap();
        });
        assert_eq!(got.ledger.len(), 4, "{:?}", got.ledger);
        assert!(!got.parked, "{:?}", got.notes);
    }

    struct Ended {
        log: String,
        notes: Vec<String>,
        ledger: String,
    }

    /// One armed attempt of sp-a: its header, the work phase ending as `work` says, the teardown.
    fn attempt_ends(work: impl FnOnce(&mut Run, &Path) -> Result<(), Abort>) -> Ended {
        let dir = testkit::TempDir::new("dwarf-pre-session-why");
        let mut vars = crate::tests::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert(
            "SPIRA_MAIL".into(),
            dir.path().join("mail").display().to_string(),
        );
        let ledger = dir.path().join("dwarf-ledger.log");
        let (seam, exec) = (
            Unverified(Seams(Default::default())),
            Calls(Default::default()),
        );
        let bd = Notes(Default::default());
        let sink = Mute::default();
        with_run_sink(
            vars,
            &bd,
            Dirty(vec![]),
            &exec,
            &|| 0,
            &seam,
            &sink,
            "",
            |r| {
                r.ledger = Ledger {
                    path: ledger.clone(),
                    dry: false,
                };
                r.s.bead = "sp-a".into();
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.record_identity("sp-a");
                let done = work(r, dir.path());
                let rc = r.work_ended(done);
                r.teardown(rc);
            },
        );
        let notes = bd.0.lock().unwrap();
        Ended {
            log: std::fs::read_to_string(dir.path().join("sp-a.log")).unwrap(),
            notes: notes
                .iter()
                .filter(|a| a[0] == "note")
                .map(|a| a[2].clone())
                .collect(),
            ledger: std::fs::read_to_string(&ledger).unwrap(),
        }
    }

    fn under_header(got: &Ended) -> &str {
        let header = got.log.find("=== spira attempt").expect("header");
        got.log[header..].split_once('\n').expect("header line").1
    }

    const GIT_SAID: &str = "fatal: could not open the index\nhint: a second line of it";

    struct NoWorktreeAdd;
    impl Git for NoWorktreeAdd {
        fn git(&self, _: &Path, args: &[&str]) -> Out {
            match args.first() {
                Some(&"worktree") => Out::fail(128, GIT_SAID),
                _ => Out::fail(1, ""),
            }
        }
    }

    fn assert_explained(got: &Ended, note_head: &str, why: &[&str]) {
        let note = got
            .notes
            .iter()
            .find(|n| n.starts_with(note_head))
            .unwrap_or_else(|| panic!("no {note_head} note: {:?}", got.notes));
        for w in why {
            assert!(under_header(got).contains(w), "{}", got.log);
            assert!(note.contains(w), "{note}");
        }
    }

    #[test_id(tsq7yf6)]
    #[test]
    fn a_lost_claim_is_one_session_on_the_ledger_and_charges_nothing() {
        // The row `Calls` shows names no holder, so this run's claim is gone.
        let got = attempt_ends(|r, _| {
            r.s.holder = "fjalar-1".into();
            r.confirm_claim_held()
        });
        let done: Vec<&str> = got
            .ledger
            .lines()
            .filter(|l| l.contains(" done "))
            .collect();
        assert_eq!(done.len(), 1, "{}", got.ledger);
        assert!(
            done[0].contains(" sp-a rc=0 status=claim-lost "),
            "{done:?}"
        );
        assert!(got.notes.is_empty(), "{:?}", got.notes);
    }

    #[test_id(ti4hpmw)]
    #[test]
    fn a_pre_session_die_writes_its_message_and_the_step_stderr_to_the_log_and_the_note() {
        let got = attempt_ends(|_, dir| {
            let work = dir.join("worktree/sp-a");
            let mut branch = "spira/sp-a".to_string();
            let e = worktree::Ensure {
                git: &NoWorktreeAdd,
                repo: dir,
                work: &work,
                bead_id: "sp-a",
                root: &dir.join("worktree"),
                base: "main",
                base_fq: "refs/heads/main",
                rune: "builder",
                now: 0,
            };
            worktree::ensure(&e, &mut branch, &|| {})
                .map(|_| ())
                .map_err(Abort::Die)
        });
        assert_explained(
            &got,
            "Pre-session death (rc=1)",
            &["could not create a worktree", GIT_SAID],
        );
        assert!(
            got.ledger.contains(" sp-a rc=1 status=pre-session "),
            "{}",
            got.ledger
        );
    }

    #[test_id(tnd8yt5)]
    #[test]
    fn a_non_zero_pre_session_exit_writes_its_reason_to_the_log_and_the_note() {
        let got = attempt_ends(|r, dir| {
            r.s.repo = dir.join("no-repo");
            r.s.repo_name = "nowhere".into();
            std::thread::scope(|sc| {
                let done = r.work(sc);
                r.hb_shutdown
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                done
            })
        });
        assert_explained(
            &got,
            "Pre-session death (rc=1)",
            &["repo:nowhere's land ref cannot be resolved"],
        );
    }

    #[test_id(t75hnb2)]
    #[test]
    fn a_harness_red_start_writes_its_reason_under_the_header_and_in_the_note() {
        let got = attempt_ends(|_, _| Err(Abort::Harness("no build base".into())));
        assert_explained(&got, "Harness red (rc=1)", &["no build base"]);
    }

    #[test_id(t6ra61w)]
    #[test]
    fn a_die_after_the_session_flag_but_before_the_launch_is_still_explained() {
        let got = attempt_ends(|r, _| {
            r.s.session_started = true;
            Err(Abort::Die("work-env: no model bin".into()))
        });
        assert_explained(
            &got,
            "Pre-session death (rc=1)",
            &["work-env: no model bin"],
        );
    }

    #[test_id(t7jgpkh)]
    #[test]
    fn a_death_after_the_session_ran_adds_no_pre_session_line() {
        let got = attempt_ends(|r, _| {
            r.s.session_started = true;
            r.s.session_exited_at = Some(0);
            Err(Abort::Die("after the session".into()))
        });
        assert!(!got.log.contains("after the session"), "{}", got.log);
        assert!(
            !got.notes.iter().any(|n| n.starts_with("Pre-session death")),
            "{:?}",
            got.notes
        );
    }

    #[test_id(tkm3p7a)]
    #[test]
    fn with_no_activation_a_pre_session_death_is_charged_and_three_of_them_park() {
        let got = deaths_before_session(&PRE_SESSION_LINE.repeat(2), 1, |state| {
            std::fs::create_dir_all(state).unwrap();
            std::fs::write(
                state.join("activation-runs"),
                format!("start {} {SHA}\nend {}\n", DEATH_AT - 900, DEATH_AT - 800),
            )
            .unwrap();
        });
        assert!(got.ledger.last().unwrap().contains(" status=pre-session "));
        assert!(
            got.notes
                .iter()
                .any(|n| n.starts_with("Pre-session death (rc=143)")),
            "{:?}",
            got.notes
        );
        assert!(!got.seam.iter().any(|(f, _)| f == "bump_requeue"));
        assert!(got.parked, "{:?}", got.notes);
    }

    fn assert_nothing_parked(got: &Refused) {
        assert!(got.holds.is_empty() && got.mails == 0, "{got:?}");
        assert!(
            !got.bd.iter().any(|a| a.iter().any(|w| w == "overseer")
                || a.iter().any(|w| w.contains("RAPID-RECUR"))),
            "{:?}",
            got.bd
        );
    }

    #[test_id(tlsxhy7)]
    #[test]
    fn a_start_refused_at_the_build_folder_lease_releases_the_bead_and_charges_and_parks_nothing() {
        let got = lease_refused_runs(&REFUSED_LINE.repeat(2), 1);
        assert_eq!(got.rcs, [0], "{got:?}");
        let last = got.ledger.last().unwrap();
        assert!(last.contains(" sp-a rc=0 status=lease-refused "), "{last}");
        assert_nothing_parked(&got);
        let seam = |f: &str| {
            got.seam
                .iter()
                .filter(|(g, _)| g == f)
                .map(|(_, a)| a.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(seam("release_own_claim"), [["sp-a"]], "{:?}", got.seam);
        // Without this the claim it made is charged at the next one.
        assert_eq!(
            seam("bump_requeue"),
            [["sp-a", "unjudged-lease-refused"]],
            "{:?}",
            got.seam
        );
        let why = "repo:spira already has 1 build folders leased, the most builds that can run at once (SPIRA_DWARF_BUILD_FOLDERS_PER_REPO)";
        assert!(
            got.log
                .iter()
                .any(|l| l.contains("cannot lease a build directory under") && l.contains(why)),
            "{:?}",
            got.log
        );
        let notes: Vec<&str> = got
            .bd
            .iter()
            .filter(|a| a[0] == "note")
            .map(|a| a[2].as_str())
            .collect();
        assert!(
            notes.len() == 1
                && notes[0].contains("build folders leased")
                && notes[0].contains("No attempt was charged"),
            "{notes:?}"
        );
    }

    #[test_id(tq4n7xe)]
    #[test]
    fn a_refusal_for_want_of_room_notes_the_disk_and_not_leased_folders() {
        let got = lease_refused_on("", 1, true);
        assert_eq!(got.rcs, [0], "{got:?}");
        assert_nothing_parked(&got);
        let notes: Vec<&str> = got
            .bd
            .iter()
            .filter(|a| a[0] == "note")
            .map(|a| a[2].as_str())
            .collect();
        assert!(
            notes.len() == 1
                && notes[0].contains("builds has 1 bytes free, under the 10% floor")
                && !notes[0].contains("folders leased"),
            "{notes:?}"
        );
        assert!(
            got.log.iter().any(|l| l.contains("1 bytes free")),
            "{:?}",
            got.log
        );
    }

    #[test_id(ttpf6wy)]
    #[test]
    fn three_lease_refusals_in_a_row_hold_nothing_and_mail_nobody() {
        let got = lease_refused_runs("", 3);
        assert_eq!(
            got.ledger
                .iter()
                .filter(|l| l.contains(" status=lease-refused "))
                .count(),
            3,
            "{:?}",
            got.ledger
        );
        assert_nothing_parked(&got);
    }

    #[test_id(tbnxohv)]
    #[test]
    fn a_lease_refusal_between_harness_reds_neither_counts_toward_a_streak_nor_ends_it() {
        let dir = testkit::TempDir::new("dwarf-refused-streak");
        let red = REFUSED_LINE.replace("status=lease-refused", "status=harness-red");
        let ledger = dir.path().join("dwarf-ledger.log");
        std::fs::write(&ledger, format!("{red}{REFUSED_LINE}{red}{REFUSED_LINE}")).unwrap();
        let lines = with_run(&NoBd, &Seams(Default::default()), Dirty(vec![]), "", |r| {
            r.conf = Conf::new(
                &Snapshot {
                    vars: {
                        let mut v = crate::tests::complete_vars();
                        v.insert("SPIRA_RUN".into(), dir.path().display().to_string());
                        v
                    },
                    ..Default::default()
                },
                Path::new("h/spira"),
            );
            r.recent_done_lines("sp-a", 3)
        });
        assert_eq!(lines, [red.trim_end(), red.trim_end()]);
    }

    #[test_id(tvg4ex4)]
    #[test]
    fn a_lease_refused_for_any_reason_but_the_ceiling_is_still_a_harness_red() {
        let dir = testkit::TempDir::new("dwarf-lease-bad-repo");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let mut vars = crate::tests::complete_vars();
        vars.insert(
            "SPIRA_DWARF_BUILD_BASE".into(),
            dir.path().join("builds").display().to_string(),
        );
        let _env = testkit::env(&[(
            spira_config::process::TOML_ENV,
            Some(toml.to_str().unwrap()),
        )]);
        let got = spira_config::process::with_fresh(|| {
            with_run_sink(
                vars,
                &NoBd,
                Dirty(vec![]),
                &Lc,
                &|| 0,
                &Seams(Default::default()),
                &Mute::default(),
                "",
                |r| {
                    r.s.bead = "sp-a".into();
                    r.s.repo_name = ".hidden".into();
                    r.lease_build_dir(dir.path())
                },
            )
        })
        .unwrap();
        assert!(
            matches!(&got, Err(crate::run::Abort::Harness(m)) if m.contains("cannot name a repository")),
            "{got:?}"
        );
    }

    struct Row(&'static str);
    impl Exec for Row {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" && args.first().map(String::as_str) == Some("show") {
                return Out::ok(self.0);
            }
            Out::ok("")
        }
    }

    fn at_session_boundary(row: &'static str) -> (bool, Vec<String>) {
        let (seam, sink) = (Seams(Default::default()), Mute::default());
        let proceeds = with_run_sink(
            super::complete_vars(),
            &NoBd,
            Dirty(vec![]),
            &Row(row),
            &|| 0,
            &seam,
            &sink,
            "",
            |r| {
                r.s.holder = "fjalar-1".into();
                r.confirm_claim_held().is_ok()
            },
        );
        let lines = sink.0.lock().unwrap().clone();
        (proceeds, lines)
    }

    #[test_id(tkxr5z0)]
    #[test]
    fn a_run_whose_row_was_released_does_not_start_its_session() {
        let (proceeds, lines) =
            at_session_boundary(r#"{"bead":{"bead_id":"sp-x","state":"READY","holder":null}}"#);
        assert!(!proceeds);
        assert!(lines.iter().any(|l| l.contains("sp-x is no longer held by fjalar-1 (row reads state=READY holder=null) — not starting a session")), "{lines:?}");
    }

    #[test_id(tjkv03c)]
    #[test]
    fn a_run_whose_row_names_another_holder_does_not_start_its_session() {
        let (proceeds, _) = at_session_boundary(
            r#"{"bead":{"bead_id":"sp-x","state":"WORKING","holder":"other-2"}}"#,
        );
        assert!(!proceeds);
    }

    #[test_id(tm3o74g)]
    #[test]
    fn a_run_still_holding_its_row_starts_its_session() {
        let (proceeds, lines) = at_session_boundary(
            r#"{"bead":{"bead_id":"sp-x","state":"WORKING","holder":"fjalar-1"}}"#,
        );
        assert!(proceeds);
        assert!(
            !lines.iter().any(|l| l.contains("no longer held")),
            "{lines:?}"
        );
    }

    #[test_id(tcz8jvk)]
    #[test]
    fn a_row_the_store_cannot_read_does_not_stop_a_session() {
        let (proceeds, _) = at_session_boundary("");
        assert!(
            proceeds,
            "an unreadable row is not evidence the claim was lost"
        );
    }

    #[test_id(txrr5le)]
    #[test]
    fn the_claimed_bead_is_read_once_however_many_steps_ask_for_it() {
        let (seam, bd) = (Seams(Default::default()), CountingBd(Default::default()));
        with_run(&bd, &seam, Dirty(vec![]), r#"[{"id":"sp-x"}]"#, |r| {
            for _ in 0..3 {
                r.held_raw();
            }
        });
        assert!(
            bd.0.lock().unwrap().is_empty(),
            "a held claim-time row is never re-read"
        );
        with_run(&bd, &seam, Dirty(vec![]), "", |r| {
            for _ in 0..3 {
                assert!(r.held_raw().contains("sp-x"));
            }
        });
        assert_eq!(
            *bd.0.lock().unwrap(),
            vec!["show sp-x --json".to_string()],
            "a directed call with no held row reads once and keeps it"
        );
    }

    /// `Run::decline()` in a world whose run directory is `run` and whose registry maps `repos`.
    fn decline(run: &Path, repos: &[&str]) -> (Option<i32>, Vec<String>) {
        let map = spira_config::process::fixture_repo_map(run, repos);
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_ALLOW_PROD_DIRTY".into(), String::new());
        vars.insert("SPIRA_RUN".into(), run.display().to_string());
        let toml = spira_config::process::fixture_toml(
            run,
            &[
                ("SPIRA_REPO_MAP", map.to_str().unwrap()),
                ("SPIRA_HOME_REPO", repos[0]),
            ],
        );
        vars.insert("SPIRA_TOML".into(), toml.display().to_string());
        let sink = Mute::default();
        let rc = with_run_sink(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Seams(Default::default()),
            &sink,
            "",
            |r| r.decline(),
        );
        let lines = sink.0.lock().unwrap().clone();
        (rc, lines)
    }

    /// `rune_free` always answers 0: any persona asking it for room is refused.
    struct Live(i64);
    impl Seam for Live {
        fn call(&self, f: &str, _: &[String]) -> Out {
            Out::ok(match f {
                "dwarf_count" => self.0.to_string(),
                "rune_free" => "0".into(),
                _ => String::new(),
            })
        }
    }

    /// `decline()` for `persona` with `live` of its dwarves running; the log lines it wrote.
    fn at_live(persona: &str, rune_vars: &[(&str, &str)], live: i64) -> (Option<i32>, Vec<String>) {
        let d = testkit::TempDir::new("dwarf-single-flight");
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        vars.insert("SPIRA_RUN".into(), d.path().display().to_string());
        let rv: BTreeMap<String, String> = rune_vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let sink = Mute::default();
        let rc = with_run_sink(
            vars,
            &NoBd,
            Dirty(vec![]),
            &Lc,
            &|| 0,
            &Live(live),
            &sink,
            "",
            |r| {
                r.rune = Rune::from_vars(persona, &rv);
                r.decline()
            },
        );
        let lines = sink.0.lock().unwrap().clone();
        (rc, lines)
    }

    #[test_id(tnzkoi3)]
    #[test]
    fn a_persona_without_single_flight_does_not_decline_for_capacity() {
        let (rc, lines) = at_live("mender", &[], 9);
        assert!(
            !lines.iter().any(|l| l.contains("at capacity")),
            "{lines:?} {rc:?}"
        );
    }

    #[test_id(te12u6o)]
    #[test]
    fn a_single_flight_persona_with_one_live_declines_at_capacity() {
        let (rc, lines) = at_live("mender", &[("RUNE_SINGLE_FLIGHT", "1")], 1);
        assert_eq!(rc, Some(0));
        assert!(
            lines.iter().any(|l| l.contains("at capacity (1/1)")),
            "{lines:?}"
        );
        let (_, lines) = at_live("mender", &[("RUNE_SINGLE_FLIGHT", "1")], 0);
        assert!(
            !lines.iter().any(|l| l.contains("at capacity")),
            "{lines:?}"
        );
    }

    fn stop_lane(run: &Path, repo: &str, lane: &str) {
        spira_config::scoped_stop::pause_repo(
            run,
            repo,
            &[lane.to_string()],
            "cutover-mode",
            "cutover",
            "world stop",
            1,
        )
        .unwrap();
    }

    #[test_id(t5b1c9d)]
    #[test]
    fn a_slain_session_is_held_by_the_halt_stamp_and_not_by_a_dwarves_lane_stop() {
        let d = testkit::TempDir::new("dwarf-checkpoint-stamp");
        stop_lane(d.path(), "fixture", "dwarves");
        let held = || {
            let mut vars = super::super::complete_vars();
            vars.insert("SPIRA_REPO".into(), "shared".into());
            vars.insert("SPIRA_RUN".into(), d.path().display().to_string());
            with_run_over(
                vars,
                &NoBd,
                Dirty(vec![]),
                &Lc,
                &|| 0,
                &Seams(Default::default()),
                "",
                |r| {
                    r.s.session_id = "sess".into();
                    r.checkpoint_across_stop()
                },
            )
        };
        assert!(
            !held(),
            "a dwarves-lane stop with no stamp leaves the plain release standing"
        );
        std::fs::write(d.path().join("world.halted"), "").unwrap();
        assert!(held(), "the halt stamp holds a slain session");
    }

    struct SlainRow(&'static str);
    impl Exec for SlainRow {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" && args.first().map(String::as_str) == Some("show") {
                return Out::ok(format!(
                    r#"{{"bead":{{"bead_id":"{}","state":"WORKING","disposition":"slain","disposition_note":"{}"}}}}"#,
                    args[1], self.0
                ));
            }
            Out::ok("")
        }
    }

    fn slain_notes(reason: &'static str, halted: bool) -> Vec<String> {
        let dir = testkit::TempDir::new("dwarf-slain-note");
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        if halted {
            std::fs::write(dir.path().join("world.halted"), "").unwrap();
        }
        let (seam, notes) = (Seams(Default::default()), Notes(Default::default()));
        with_run_over(
            vars,
            &notes,
            Dirty(vec![]),
            &SlainRow(reason),
            &|| 0,
            &seam,
            "",
            |r| {
                r.s.bead = "sp-a".into();
                r.s.dwarf = "eitri".into();
                r.s.session_id = "sess".into();
                r.hb_done.store(true, std::sync::atomic::Ordering::SeqCst);
                r.teardown(0);
            },
        );
        let all = notes.0.lock().unwrap();
        all.iter()
            .filter(|a| a[0] == "note")
            .map(|a| a[2].clone())
            .collect()
    }

    #[test_id(t6olho0)]
    #[test]
    fn a_stopped_session_leaves_one_note_naming_the_dwarf_and_the_reason() {
        let reason = "stopped: stacked on sp-x at abc, which a round or gate found red";
        let notes = slain_notes(reason, false);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("eitri") && notes[0].contains(reason),
            "{notes:?}"
        );
    }

    #[test_id(t098g91)]
    #[test]
    fn a_stop_with_no_recorded_reason_says_so() {
        let notes = slain_notes("", false);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("no reason was recorded"), "{notes:?}");
    }

    #[test_id(ty469ci)]
    #[test]
    fn a_stopped_session_under_a_world_halt_leaves_the_checkpoint_note_only() {
        let notes = slain_notes("world stop", true);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(
            notes[0].contains("Checkpointed across a world stop"),
            "{notes:?}"
        );
    }

    #[test_id(tao9mrp)]
    #[test]
    fn a_dwarf_declines_only_when_the_dwarves_lane_is_stopped_on_every_registered_repo() {
        let d = testkit::TempDir::new("dwarf-dwarves-lane");
        let repos = ["fixture", "other"];
        assert_eq!(
            decline(d.path(), &repos).0,
            None,
            "nothing stopped: the dwarf goes on"
        );
        stop_lane(d.path(), "fixture", "rounds");
        stop_lane(d.path(), "other", "rounds");
        assert_eq!(
            decline(d.path(), &repos).0,
            None,
            "another lane's stop is no decline"
        );
        stop_lane(d.path(), "fixture", "dwarves");
        assert_eq!(
            decline(d.path(), &repos).0,
            None,
            "one repo still takes dwarves"
        );
        stop_lane(d.path(), "other", "dwarves");
        let (rc, lines) = decline(d.path(), &repos);
        assert_eq!(rc, Some(0));
        assert!(lines.iter().any(|l| l.contains("builder: skipped — the dwarves lane of fixture is stopped on purpose by cutover-mode") && l.contains("world stop")), "{lines:?}");
    }

    // covers: UC-dwarf-execution-16
    #[test_id(tmhpotq)]
    #[test]
    fn own_dirty_hand_on_is_refused_and_requeued_with_the_note() {
        let (reopens, cause) = run(vec!["w/own"]);
        assert_eq!(reopens.len(), 1);
        assert_eq!(reopens[0][1], crate::verdict::PROD_DIRTY);
        assert!(
            reopens[0][2].contains("Modified paths:\n   M f")
                && reopens[0][2].contains("SPIRA_ALLOW_PROD_DIRTY=1"),
            "{:?}",
            reopens[0]
        );
        assert_eq!(cause.as_deref(), Some(crate::verdict::PROD_DIRTY));
    }

    // covers: UC-dwarf-execution-16
    #[test_id(tax0hgt)]
    #[test]
    fn dirty_shared_checkout_lets_the_hand_on_stand() {
        let (reopens, cause) = run(vec!["shared"]);
        assert!(reopens.is_empty(), "sp-nqtrg: {reopens:?}");
        assert_eq!(cause, None);
    }

    struct BlockedLc(&'static str);
    impl Exec for BlockedLc {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog != "spira-lc" || args.first().map(String::as_str) != Some("show") {
                return Out::ok("");
            }
            match args[1].as_str() {
                "sp-x" => Out::ok(format!(
                    r#"{{"bead":{{"bead_id":"sp-x","state":"WORKING","claim":{{"blocks":["{}"]}}}}}}"#,
                    self.0
                )),
                "sp-dep" => Out::ok(
                    r#"{"bead":{"bead_id":"sp-dep","state":"LANDED","updated_at":1795123820}}"#,
                ),
                _ => Out {
                    code: 2,
                    stdout: String::new(),
                    stderr: "down".into(),
                },
            }
        }
    }
    struct OnBase;
    impl Git for OnBase {
        fn git(&self, _: &Path, args: &[&str]) -> Out {
            match args[0] {
                "log" if args.contains(&"sp-dep") => Out::ok("8ce75d2da5\n"),
                "rev-parse" => Out::ok("head\n"),
                _ => Out {
                    code: 1,
                    stdout: String::new(),
                    stderr: String::new(),
                },
            }
        }
    }

    #[test_id(t9kq3ve)]
    #[test]
    fn a_builder_in_a_repository_with_no_test_sandbox_is_told_to_run_work_test() {
        static LC: BlockedLc = BlockedLc("sp-dep");
        let tree = testkit::TempDir::new("dwarf-suite-brief");
        let brief_of = |work: &Path| {
            let builder = Rune::from_vars("builder", &Default::default());
            rendered_task(&LC, "other", builder, |r| {
                r.write_static_prompt(work, "", "", "")
            })
        };
        assert!(brief_of(tree.path()).contains(crate::brief::SUITE_TESTS));
        std::fs::create_dir_all(tree.path().join("tools/test-sandbox")).unwrap();
        std::fs::write(tree.path().join("tools/test-sandbox/runner"), "").unwrap();
        assert!(!brief_of(tree.path()).contains("Tests in this repository"));
    }

    fn task_brief_over(exec: &dyn Exec) -> String {
        task_brief_in(exec, "other")
    }

    fn task_brief_in(exec: &dyn Exec, repo_name: &str) -> String {
        let builder = Rune::from_vars("builder", &Default::default());
        rendered_task(exec, repo_name, builder, |r| {
            r.write_static_prompt(Path::new("w"), "", "", "")
        })
    }

    fn rendered_task(
        exec: &dyn Exec,
        repo_name: &str,
        rune: Rune,
        render: impl FnOnce(&mut Run) -> Result<(), Abort>,
    ) -> String {
        let dir = testkit::TempDir::new("dwarf-deps-brief");
        std::fs::create_dir_all(dir.path().join("runes")).unwrap();
        let template = format!("runes/{}.md", rune.name);
        std::fs::write(dir.path().join(template), "You are a builder.").unwrap();
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_RUN".into(), dir.path().display().to_string());
        vars.insert("SPIRA_HOME_REPO".into(), "spira".into());
        let raw = r#"{"id":"sp-x","title":"t","description":"d","notes":"waits on sp-dep"}"#;
        let (seam, sink) = (Seams(Default::default()), Mute::default());
        let original = vars.clone();
        let conf = Conf::new(
            &Snapshot {
                vars,
                ..Default::default()
            },
            dir.path(),
        );
        let env = Env::new(original, Default::default());
        let git = OnBase;
        let mut r = Run {
            d: Deps {
                bd: &NoBd,
                seam: &seam,
                git: &git,
                exec,
                launcher: &NoLaunch,
                sink: &sink,
                env: &env,
                clock: &|| 0,
                sleep: &|_| {},
                readers: &crate::restrict::NoReaders,
            },
            ledger: Ledger {
                path: PathBuf::from("nonexistent/ledger"),
                dry: true,
            },
            conf,
            rune,
            snap: Snapshot::default(),
            mode: Mode::DryRun,
            pid: 1,
            own_unit: String::new(),
            t0: 0,
            bus: spira_pub::report::Bus::Off,
            claim_bin: String::new(),
            stop: Arc::new(Stop::default()),
            hb_shutdown: Arc::new(AtomicBool::new(false)),
            hb_done: Arc::new(AtomicBool::new(false)),
            rune_file: PathBuf::new(),
            s: State {
                bead: "sp-x".into(),
                branch: "b".into(),
                repo: PathBuf::from("repo"),
                claimed_raw: raw.into(),
                base_fq: "local/main".into(),
                repo_name: repo_name.into(),
                ..Default::default()
            },
        };
        assert!(render(&mut r).is_ok(), "the prompt is written");
        std::fs::read_to_string(dir.path().join(format!("{}.task.md", r.s.bead))).unwrap()
    }

    struct NotedBd;
    impl Bd for NotedBd {
        fn bd(&self, _: &[String]) -> Out {
            Out::ok("[]")
        }
        fn text(&self, id: &str) -> Out {
            Out::ok(format!(
                "{id} · t\n\nDESCRIPTION\nd\n\nNOTES\nthe-note-text\n"
            ))
        }
    }

    /// The task prompt written for `name`'s shipped rune over an item carrying a note.
    fn noted_task(name: &str) -> String {
        static BD: NotedBd = NotedBd;
        let shipped = |file: String| {
            std::fs::read_to_string(testkit::manifest_dir().join("../spira/runes").join(file))
        };
        let text = shipped(format!("{name}.rune")).unwrap();
        let mut vars: std::collections::BTreeMap<String, String> =
            spira_config::rune_file::parse(name, &text, &|_| None)
                .unwrap()
                .into_iter()
                .collect();
        // The fixture renders no memories, so a core statute would be missing.
        vars.remove("RUNE_STATUTE_CORE");
        let template = shipped(format!("{name}.md")).unwrap();
        let row = serde_json::json!({"id": "sp-x", "title": "t", "description": "the-description-text", "notes": "the-note-text"});
        rendered_task(
            &BlockedLc("sp-dep"),
            "other",
            Rune::from_vars(name, &vars),
            |r| {
                std::fs::write(r.home().join(format!("runes/{name}.md")), template).unwrap();
                r.d.bd = &BD;
                r.s.claimed_raw = row.to_string();
                r.write_brief(Path::new("w"), 0, ("", ""), "", "", "", &[])
            },
        )
    }

    fn shipped_rune_names() -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(testkit::manifest_dir().join("../spira/runes"))
                .unwrap()
                .filter_map(|e| e.unwrap().file_name().into_string().ok())
                .filter_map(|f| f.strip_suffix(".rune").map(str::to_string))
                .collect();
        names.sort();
        names
    }

    #[test_id(tb09jwu)]
    #[test]
    fn every_shipped_rune_not_declared_otherwise_is_shown_the_note() {
        let names = shipped_rune_names();
        for known in ["builder", "skuld"] {
            assert!(names.iter().any(|n| n == known), "{names:?}");
        }
        let unshown: Vec<&String> = names
            .iter()
            .filter(|n| *n != "steward")
            .filter(|n| !noted_task(n).contains("the-note-text"))
            .collect();
        assert!(unshown.is_empty(), "shown no note: {unshown:?}");
    }

    #[test_id(t07ty4g)]
    #[test]
    fn a_withholding_rune_is_shown_no_note_whichever_way_its_brief_is_written() {
        static BD: NotedBd = NotedBd;
        for (static_prompt, template) in [(false, "{{BEAD}}"), (true, "builder")] {
            let mut vars = vec![("RUNE_NOTES_WITHHELD".to_string(), "why".to_string())];
            if static_prompt {
                vars.push(("RUNE_STATIC_PROMPT".to_string(), "1".to_string()));
            }
            let rune = Rune::from_vars("builder", &vars.into_iter().collect());
            let row =
                serde_json::json!({"id": "sp-x", "description": "d", "notes": "the-note-text"});
            let task = rendered_task(&BlockedLc("sp-dep"), "other", rune, |r| {
                std::fs::write(r.home().join("runes/builder.md"), template).unwrap();
                r.d.bd = &BD;
                r.s.claimed_raw = row.to_string();
                r.write_brief(Path::new("w"), 0, ("", ""), "", "", "", &[])
            });
            assert!(!task.contains("the-note-text"), "{static_prompt}: {task}");
        }
    }

    /// The content door's answer to a listing of the Skuld requests: a chain of three, newest first.
    struct Requests(Result<&'static str, &'static str>);
    impl Bd for Requests {
        fn bd(&self, a: &[String]) -> Out {
            if a.first().map(String::as_str) != Some("list") {
                return Out::ok("[]");
            }
            match self.0 {
                Ok(rows) => Out::ok(rows),
                Err(why) => Out {
                    code: 1,
                    stdout: String::new(),
                    stderr: format!("{why}\n"),
                },
            }
        }
    }

    const CHAIN: &str = r#"[
        {"id":"sp-third","description":"Redraft of: sp-first","created_at":"3"},
        {"id":"sp-second","description":"Redraft of: sp-first","created_at":"2"},
        {"id":"sp-other","description":"another","created_at":"2"},
        {"id":"sp-first","description":"the request","created_at":"1"}
    ]"#;

    fn skuld_task(bd: &'static Requests, id: &str, description: &str) -> String {
        let row = serde_json::json!({"id": id, "description": description});
        skuld_task_of(bd, id, row.to_string())
    }

    fn skuld_task_of(bd: &'static Requests, id: &str, claimed_raw: String) -> String {
        let vars = [("RUNE_PERMISSIONS".to_string(), "enforced".to_string())];
        let rune = Rune::from_vars("skuld", &vars.into_iter().collect());
        rendered_task(&BlockedLc("sp-dep"), "spira", rune, |r| {
            std::fs::write(
                r.home().join("runes/skuld.md"),
                include_str!("../../spira/runes/skuld.md"),
            )
            .unwrap();
            r.d.bd = bd;
            r.s.bead = id.into();
            r.s.claimed_raw = claimed_raw;
            r.write_prompt(Path::new("w"), 0, "", "", "", &[])
        })
    }

    #[test_id(td6w1wf)]
    #[test]
    fn a_first_draft_brief_has_no_chain_text() {
        static BD: Requests = Requests(Ok(CHAIN));
        let task = skuld_task(&BD, "sp-first", "the request");
        for unsaid in ["work read sp-", "is a redraft", "{{CHAIN}}"] {
            assert!(!task.contains(unsaid), "{unsaid}: {task}");
        }
    }

    #[test_id(tuf48dd)]
    #[test]
    fn a_rendered_prompt_names_the_scratch_the_session_may_write() {
        let vars = [("RUNE_PERMISSIONS".to_string(), "enforced".to_string())];
        let rune = Rune::from_vars("skuld", &vars.into_iter().collect());
        let mut dir = PathBuf::new();
        let task = rendered_task(&BlockedLc("sp-dep"), "spira", rune, |r| {
            dir = Run::session_scratch(r.run_dir(), "sp-x");
            std::fs::write(
                r.home().join("runes/skuld.md"),
                "<!-- task -->\nwrite under {{SCRATCH}} only",
            )
            .unwrap();
            r.write_prompt(Path::new("w"), 0, "", "", "", &[])
        });
        let said = format!("write under {} only", dir.display());
        assert!(task.contains(&said), "{said}: {task}");
    }

    #[test_id(t9iw13z)]
    #[test]
    fn an_enforced_runes_task_names_no_command_it_would_be_refused() {
        let task = |permissions: &str| {
            let vars = [("RUNE_PERMISSIONS".to_string(), permissions.to_string())];
            let rune = Rune::from_vars("skuld", &vars.into_iter().collect());
            rendered_task(&BlockedLc("sp-dep"), "spira", rune, |r| {
                r.write_prompt(Path::new("w"), 0, "PRIOR-WORK", "SLAIN", "", &[])
            })
        };
        let open = task("");
        for said in ["PRIOR-WORK", "SLAIN", "work superseded-by", "git -C w log"] {
            assert!(open.contains(said), "positive control: {said}\n{open}");
        }
        let enforced = task("enforced");
        for unsaid in ["PRIOR-WORK", "SLAIN", "work superseded-by", "git -C"] {
            assert!(!enforced.contains(unsaid), "{unsaid}\n{enforced}");
        }
    }

    #[test_id(txcfrj4)]
    #[test]
    fn a_claimed_beads_task_brief_opens_with_the_state_of_its_landed_blocker_before_the_notes() {
        let task = task_brief_over(&BlockedLc("sp-dep"));
        let line = task
            .find("sp-dep LANDED since 2026-11-19T21:30:20Z, 8ce75d2da5 on the landing ref")
            .unwrap_or_else(|| panic!("{task}"));
        assert!(
            line < task
                .find("waits on sp-dep")
                .expect("the notes are in the brief"),
            "{task}"
        );
    }

    #[test_id(tmprw7d)]
    #[test]
    fn a_blocker_the_store_cannot_read_is_named_in_the_task_brief_not_dropped() {
        let task = task_brief_over(&BlockedLc("sp-gone"));
        assert!(
            task.contains("- sp-gone state cannot tell (rc=2: down)"),
            "{task}"
        );
    }

    static OTEL: Mutex<()> = Mutex::new(());

    struct NoCommits;
    impl Git for NoCommits {
        fn git(&self, _: &Path, _: &[&str]) -> Out {
            Out {
                code: 1,
                stdout: String::new(),
                stderr: String::new(),
            }
        }
    }

    struct SubmittedAt(Option<i64>);
    impl Exec for SubmittedAt {
        fn exec(&self, prog: &str, args: &[String], _: Option<Vec<u8>>, _: Option<&Path>) -> Out {
            if prog == "spira-lc" && args.first().map(String::as_str) == Some("show") {
                return match self.0 {
                    Some(at) => Out::ok(format!(
                        r#"{{"bead":{{"bead_id":"{}","state":"SUBMITTED","since":{at}}}}}"#,
                        args[1]
                    )),
                    None => Out::ok(format!(
                        r#"{{"bead":{{"bead_id":"{}","state":"WORKING","since":1}}}}"#,
                        args[1]
                    )),
                };
            }
            Out::ok("")
        }
    }

    struct ExitsAt<'a>(&'a std::sync::atomic::AtomicI64, i64);
    impl Launcher for ExitsAt<'_> {
        fn run(&self, _: &SessionSpec, _: &Stop) -> i32 {
            self.0.store(self.1, std::sync::atomic::Ordering::SeqCst);
            0
        }
    }

    /// A loopback sink answering pushes until the run's closing push (`finish`'s run
    /// count) or a minute; yields each request's raw bytes. Other tests' events may land here.
    fn sink_until_finish() -> (String, std::thread::JoinHandle<Vec<Vec<u8>>>) {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        l.set_nonblocking(true).unwrap();
        let h = std::thread::spawn(move || {
            let give_up = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut pushes: Vec<Vec<u8>> = Vec::new();
            while std::time::Instant::now() < give_up
                && !pushes
                    .last()
                    .is_some_and(|p| has(p, b"spira_component_invocations"))
            {
                // clock-safe: caps the wait for the run's closing push
                let Ok((mut c, _)) = l.accept() else {
                    std::thread::yield_now();
                    continue;
                };
                c.set_nonblocking(false).unwrap();
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                loop {
                    let got = c.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..got]);
                    let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") else {
                        continue;
                    };
                    let head = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                    let len: usize = head
                        .split("content-length: ")
                        .nth(1)
                        .unwrap()
                        .split("\r\n")
                        .next()
                        .unwrap()
                        .parse()
                        .unwrap();
                    if buf.len() >= i + 4 + len {
                        break;
                    }
                }
                c.write_all(b"HTTP/1.1 204 No Content\r\n\r\n").unwrap();
                pushes.push(buf);
            }
            pushes
        });
        (addr, h)
    }

    fn has(hay: &[u8], needle: &[u8]) -> bool {
        hay.windows(needle.len()).any(|w| w == needle)
    }

    /// The pushes a run makes when its session exits at `T0 + 300` and its
    /// teardown ends at `T0 + 354`, the lifecycle row saying SUBMITTED since `submitted_at`.
    fn pushed_after_submit(submitted_at: Option<i64>) -> Vec<Vec<u8>> {
        use std::sync::atomic::{AtomicI64, Ordering};
        let _g = OTEL.lock().unwrap_or_else(|e| e.into_inner());
        let work = testkit::TempDir::new("dwarf-after-submit");
        let w = work.path().to_path_buf();
        let now = AtomicI64::new(T0);
        let launcher = ExitsAt(&now, T0 + 300);
        let (addr, sink) = sink_until_finish();
        spira_otel::metrics::process::begin_with("dwarf", || Some(addr.clone()));
        let mut vars = super::complete_vars();
        vars.insert("SPIRA_REPO".into(), "shared".into());
        let cwd = std::env::current_dir().unwrap();
        let clock = || now.load(Ordering::SeqCst);
        with_run_launching(
            vars,
            &NoBd,
            NoCommits,
            &SubmittedAt(submitted_at),
            &clock,
            &Seams(Default::default()),
            &Mute::default(),
            &launcher,
            "",
            |r| {
                r.s.logf = Some(w.join("log"));
                let bin = w.join("model-bin");
                std::fs::create_dir_all(&bin).unwrap();
                testkit::write_exe(bin.join("work"), "#!/bin/sh\n");
                r.d.env.set(
                    spira_config::release_env::MODEL_BIN_OVERRIDE_ENV,
                    &bin.display().to_string(),
                );
                r.conf.run = w.join("run");
                r.session(&w).map_err(|a| format!("{a:?}")).unwrap();
                now.store(T0 + 354, Ordering::SeqCst);
                r.teardown(0);
            },
        );
        std::env::set_current_dir(cwd).unwrap();
        spira_otel::metrics::process::finish(0);
        sink.join().unwrap()
    }

    #[test_id(tjylxaq)]
    #[test]
    fn a_submitted_run_pushes_how_long_its_session_and_its_teardown_held_the_slot_after_submit() {
        let pushes = pushed_after_submit(Some(T0));
        for (part, secs) in [("session", 300.0f64), ("teardown", 54.0)] {
            let one = pushes
                .iter()
                .find(|p| has(p, part.as_bytes()))
                .unwrap_or_else(|| {
                    panic!(
                        "no push for {part}: {:?}",
                        pushes
                            .iter()
                            .map(|p| String::from_utf8_lossy(p).into_owned())
                            .collect::<Vec<_>>()
                    )
                });
            for want in ["dwarf_after_submit_seconds", "builder", "submitted"] {
                assert!(
                    has(one, want.as_bytes()),
                    "{want} missing from the {part} push: {}",
                    String::from_utf8_lossy(one)
                );
            }
            assert!(has(one, &secs.to_le_bytes()), "{part} should be {secs}");
        }
    }

    #[test_id(tqy141m)]
    #[test]
    fn a_run_that_never_submitted_pushes_no_after_submit_seconds() {
        let pushes = pushed_after_submit(None);
        assert!(
            pushes
                .iter()
                .any(|p| has(p, b"spira_component_invocations")),
            "positive control: the run's own closing push arrived"
        );
        assert!(!pushes.iter().any(|p| has(p, b"dwarf_after_submit_seconds")));
    }
}
