//! One effect, run whole: the runner each task ran in the scheduler, with the store calls and
//! in-runner refusals it made there.

use tasks_batcher::batcher_forge::{self as bf, edge as forge};
use tasks_batcher::batcher_local::{self as bl, edge as local};
use tasks_sentinel::gate_worker;
use tasks_sweeps::roundvm_section;

use crate::env::Env;

/// One effect's runner: the environment and the request's input in, the reply out.
pub type Runner = fn(&Env, &str) -> Result<String, String>;

/// Every effect the program runs, by name.
pub const TABLE: &[(&str, Runner)] = &[
    (gate_worker::OBSERVE, |env, input| {
        gate_worker::observe(&env.gate(), input)
    }),
    (gate_worker::TIP, |env, input| {
        gate_worker::tip(&env.gate(), input)
    }),
    (gate_worker::CLAIM, |env, input| {
        gate_worker::claim(&env.gate(), input)
    }),
    (gate_worker::DISCARD, |env, input| {
        gate_worker::discard(&env.gate(), input)
    }),
    (gate_worker::RECOVER, |env, input| {
        gate_worker::recover(&env.gate(), input)
    }),
    (gate_worker::RETAIN_OUTPUT, |env, input| {
        gate_worker::retain_output(&env.gate(), input)
    }),
    (gate_worker::COMPLETE, |env, input| {
        gate_worker::complete(&env.gate(), input)
    }),
    (roundvm_section::OBSERVE, |env, _| {
        roundvm_section::observe(&(env.vm_config)()?, env.clock.now_ms() / 1000)
    }),
    (roundvm_section::PUBLISH, |env, _| {
        roundvm_section::publish(
            &(env.vm_config)()?,
            env.lc.clone(),
            env.clock.now_ms() / 1000,
        )
    }),
    (bl::OBSERVE, |env, input| {
        local::observe(&env.batcher(), input)
    }),
    (bl::FETCH, |env, input| local::fetch(&env.batcher(), input)),
    (bl::ASSEMBLE, |env, input| {
        local::assemble(&env.batcher(), input)
    }),
    (bl::ROUND_OPEN, |env, input| {
        local::round_open(&env.batcher(), input)
    }),
    (bl::CORPUS, |env, input| {
        local::corpus(&env.batcher(), input)
    }),
    (bl::STAGE, |env, input| local::stage(&env.batcher(), input)),
    (bl::STAGE_TEST, |env, input| {
        local::stage_test(&env.batcher(), input)
    }),
    (bl::NOTE_LEFT_OUT, |env, input| {
        local::note_left_out(&env.batcher(), input)
    }),
    (bl::EJECT, |env, input| local::eject(&env.batcher(), input)),
    (bl::EJECT_GATE_RED, |env, input| {
        local::eject_gate_red(&env.batcher(), input)
    }),
    (bl::WITHDRAW, |env, input| {
        local::withdraw(&env.batcher(), input)
    }),
    (bl::REBASE_STALE, |env, input| {
        local::rebase_stale(&env.batcher(), input)
    }),
    (bl::CERTIFY, |env, input| {
        local::certify(&env.batcher(), input)
    }),
    (bl::LC_CERTIFY, |env, input| {
        local::lc_certify(&env.batcher(), input)
    }),
    (bl::LAND, |env, input| local::land(&env.batcher(), input)),
    (bl::ABANDON, |env, input| {
        local::abandon(&env.batcher(), input)
    }),
    (bl::PROMOTE, |env, input| {
        local::promote(&env.batcher(), input)
    }),
    (bl::REDRIVE, |env, input| {
        local::redrive(&env.batcher(), input)
    }),
    (bl::FILE, |env, input| local::file(&env.batcher(), input)),
    (bl::SUPERSEDE_REDS, |env, input| {
        local::supersede_reds(&env.batcher(), input)
    }),
    (bl::CLEAR_LANDED, |env, input| {
        local::clear_landed(&env.batcher(), input)
    }),
    (bl::PAUSE, |env, input| local::pause(&env.batcher(), input)),
    (bl::PAUSE_ASK, |env, input| {
        local::pause_ask(&env.batcher(), input)
    }),
    (bl::PAUSE_ALARM, |env, input| {
        local::pause_alarm(&env.batcher(), input)
    }),
    (bl::PAUSE_CLEAR, |env, input| {
        local::pause_clear(&env.batcher(), input)
    }),
    (bl::KEEP_CERTIFY_OUTPUT, |env, input| {
        local::keep_certify_output(&env.batcher(), input)
    }),
    (bl::STOP_SCOPES, |env, input| {
        local::stop_scopes(&env.batcher(), input)
    }),
    (bl::IMAGE_BUILD, |env, input| {
        local::image_build(&env.batcher(), input)
    }),
    (bl::IMAGE_CLEAN, |env, input| {
        local::image_clean(&env.batcher(), input)
    }),
    (bl::IMAGE_REWORK, |env, input| {
        local::image_rework(&env.batcher(), input)
    }),
    (bf::OBSERVE, |env, input| {
        forge::observe(&env.batcher(), input)
    }),
    (bf::ARM, |env, input| forge::arm(&env.batcher(), input)),
    (bf::FETCH, |env, input| forge::fetch(&env.batcher(), input)),
    (bf::ASSEMBLE, |env, input| {
        forge::assemble(&env.batcher(), input)
    }),
    (bf::WITHDRAW, |env, input| {
        forge::withdraw(&env.batcher(), input)
    }),
    (bf::SHOTS, |env, input| forge::shots(&env.batcher(), input)),
    (bf::BATCH_OPEN, |env, input| {
        forge::batch_open(&env.batcher(), input)
    }),
    (bf::FILE, |env, input| forge::file(&env.batcher(), input)),
    (bf::VERDICT_WRITE, |env, input| {
        forge::verdict_write(&env.batcher(), input)
    }),
    (bf::NOTE_LEFT_OUT, |env, input| {
        forge::note_left_out(&env.batcher(), input)
    }),
];

/// The effect `name` on `input`; an effect the program does not run is refused by name.
pub fn run(env: &Env, name: &str, input: &str) -> Result<String, String> {
    match TABLE.iter().find(|(n, _)| *n == name) {
        Some((_, runner)) => runner(env, input),
        None => Err(format!("{} runs no effect {name:?}", crate::NAME)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use landing_pass::gateq::{GateQueue, Job};
    use runtime::ports::{Clock, Proc, ProcOutput, ProcSpec};

    use super::*;

    pub(crate) type Said = Arc<Mutex<Vec<String>>>;

    const NOW_MS: u64 = 1_792_540_800_000;
    const REPO: &str = "app";
    const CHECKOUT: &str = "checkouts/app";

    struct At;

    impl Clock for At {
        fn now_ms(&self) -> u64 {
            NOW_MS
        }
    }

    /// git, with `feature` at `abc123` in every checkout; each run is told.
    struct Git(Said);

    impl Proc for Git {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", spec.prog, spec.args.join(" ")));
            let at = spec.args.last().is_some_and(|r| r == "refs/heads/feature");
            Ok(ProcOutput {
                code: Some(if at { 0 } else { 1 }),
                stdout: if at { b"abc123\n".to_vec() } else { vec![] },
                stderr: vec![],
            })
        }
    }

    pub(crate) fn env(run: &Path, said: &Said) -> Env {
        let (say_said, hold_said) = (said.clone(), said.clone());
        Env {
            run_dir: run.to_path_buf(),
            lc: spira_store::lc_call::LcClient::socket(run.join("no-store.sock")),
            clock: Arc::new(At),
            proc: Arc::new(Git(said.clone())),
            pins: Box::new(|k| Err(format!("{k} is not pinned here"))),
            units: None,
            vm_state_dir: None,
            say: Arc::new(move |topic, payload| {
                say_said
                    .lock()
                    .unwrap()
                    .push(format!("say {topic} {}", payload["phase"]));
            }),
            repo_root: Box::new(|repo| Ok((repo == REPO).then(|| CHECKOUT.to_string()))),
            hold: Box::new(move |bead, why| {
                hold_said
                    .lock()
                    .unwrap()
                    .push(format!("hold {bead}: {why}"));
                Ok(())
            }),
            vm_config: Box::new(|| Err("no VM pool is configured here".into())),
            batcher_env: Box::new(|| Ok(batcher_cut::io::lifecycle_tests_env(Path::new(".")))),
            find_repo: Box::new(|_, name| {
                (name == REPO)
                    .then(|| batcher_cut::io::Repo {
                        name: REPO.into(),
                        path: CHECKOUT.into(),
                        base: "main".into(),
                        forge: "forge".into(),
                        land: batcher_cut::io::Land::Local,
                    })
                    .ok_or_else(|| format!("{name}: the registry has no row for it"))
            }),
            refs: spira_pub::refs::RefBus::off(),
            round_land: Box::new(|_, _, _| Err("no queue here".into())),
            rounds: Box::new(|_| Err("no store here".into())),
            send_ask: Box::new(|_| Err("no mail here".into())),
            raise_alarm: Box::new(|_| Err("no incident here".into())),
            clear_alarm: Box::new(|_| Err("no incident here".into())),
        }
    }

    fn leg_of(leg: &bl::Leg) -> String {
        serde_json::to_string(leg).unwrap()
    }

    fn queued(run: &Path, deaths: &[&str]) -> Job {
        let mut job = Job::new(REPO, "feature", "sp-red", "abc123", false);
        job.deaths = deaths.iter().map(|d| d.to_string()).collect();
        assert!(GateQueue::new(run).enqueue(&job).unwrap());
        job
    }

    fn slot_job(job: &Job) -> String {
        serde_json::to_string(&gate_worker::SlotJob {
            slot: 0,
            job: gate_worker::task_job(job),
        })
        .unwrap()
    }

    /// The gate leg of slot 0 ended with `rc` and `out` where the leg writes them; the filing
    /// `complete` is sent.
    fn ended(run: &Path, job: &Job, rc: i32, out: &str) -> String {
        let job = gate_worker::task_job(job);
        let (out_path, rc_path) =
            gate_worker::leg_paths(&run.display().to_string(), 0, "gate", &job);
        std::fs::create_dir_all(Path::new(&out_path).parent().unwrap()).unwrap();
        std::fs::write(&out_path, out).unwrap();
        std::fs::write(&rc_path, format!("{rc}\n")).unwrap();
        serde_json::to_string(&gate_worker::Filing {
            slot: 0,
            job,
            rc: Some(rc),
            out_path,
            started_ms: NOW_MS - 60_000,
            finished_ms: NOW_MS,
        })
        .unwrap()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    #[test_id(t5bs0zn)]
    #[test]
    fn a_red_job_is_claimed_from_the_inbox_and_its_verdict_filed_in_done_with_no_hold() {
        let root = testkit::TempDir::new("git-gate-red");
        let dir = root.path();
        let said: Said = Arc::default();
        let env = env(dir, &said);
        let job = queued(dir, &[]);
        let gate = dir.join("gate-worker");
        let file = names(&gate.join("inbox")).pop().unwrap();

        let claimed = run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
        assert_eq!(claimed, format!("slot 0 claimed {REPO}.feature.abc123"));
        assert!(names(&gate.join("inbox")).is_empty());
        assert_eq!(names(&gate.join("claimed/0")), [file.as_str()]);

        let filing = ended(dir, &job, 1, "gate: VERDICT=FAIL suite=unit\n");
        let filed = run(&env, gate_worker::COMPLETE, &filing).unwrap();
        assert_eq!(filed, format!("{REPO}.feature.abc123 → FAIL"));
        assert!(names(&gate.join("claimed/0")).is_empty());
        assert_eq!(names(&gate.join("done")), [file.as_str()]);
        let done: landing_pass::gateq::Done =
            serde_json::from_str(&std::fs::read_to_string(gate.join("done").join(&file)).unwrap())
                .unwrap();
        assert_eq!(done.run.outcome.word(), "FAIL");
        assert_eq!(done.run.suite, "unit");
        assert!(names(&gate.join("legs/0")).is_empty(), "the leg's files go");
        assert_eq!(
            *said.lock().unwrap(),
            [
                format!("say gate/{REPO}/sp-red \"claimed\""),
                format!("say gate/{REPO}/sp-red \"verdict\""),
            ]
        );
    }

    #[test_id(t3hkd8t)]
    #[test]
    fn a_tip_that_dies_at_its_cap_a_second_time_is_filed_and_its_bead_held() {
        let root = testkit::TempDir::new("git-gate-held");
        let dir = root.path();
        let said: Said = Arc::default();
        let env = env(dir, &said);
        let job = queued(dir, &["ran=2700s"]);
        run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();

        let filing = ended(dir, &job, 75, "gate: VERDICT=NO_VERDICT reason=over-cap\n");
        let filed = run(&env, gate_worker::COMPLETE, &filing).unwrap();
        assert_eq!(filed, format!("{REPO}.feature.abc123 → held (hold placed)"));
        let gate = dir.join("gate-worker");
        assert!(names(&gate.join("inbox")).is_empty() && names(&gate.join("claimed/0")).is_empty());
        let file = names(&gate.join("done")).pop().unwrap();
        let done: landing_pass::gateq::Done =
            serde_json::from_str(&std::fs::read_to_string(gate.join("done").join(file)).unwrap())
                .unwrap();
        assert_eq!(done.run.reason.as_deref(), Some("died-twice"));
        assert_eq!(done.job.deaths.len(), 2);
        assert!(said
            .lock()
            .unwrap()
            .contains(&"hold sp-red: gate: no verdict twice on abc123 (over-cap)".to_string()));
    }

    #[test_id(tvwk7yq)]
    #[test]
    fn a_tip_is_read_with_git_in_the_registered_checkout_and_an_unregistered_repo_has_none() {
        let root = testkit::TempDir::new("git-gate-tip");
        let said: Said = Arc::default();
        let env = env(root.path(), &said);
        let job = Job::new(REPO, "feature", "sp-red", "abc123", false);
        assert_eq!(
            run(&env, gate_worker::TIP, &slot_job(&job)),
            Ok("abc123".into())
        );
        assert_eq!(
            *said.lock().unwrap(),
            [format!(
                "git -C {CHECKOUT} rev-parse --verify --quiet refs/heads/feature"
            )]
        );
        let elsewhere = Job::new("other", "feature", "sp-red", "abc123", false);
        assert_eq!(
            run(&env, gate_worker::TIP, &slot_job(&elsewhere)),
            Ok(String::new())
        );
        assert_eq!(
            said.lock().unwrap().len(),
            1,
            "no git is run for an unregistered repo"
        );
    }

    #[test_id(tx6x2pp)]
    #[test]
    fn a_discarded_claim_is_dropped_and_a_recovered_one_goes_back_to_the_inbox() {
        let root = testkit::TempDir::new("git-gate-drop");
        let dir = root.path();
        let said: Said = Arc::default();
        let env = env(dir, &said);
        let gate = dir.join("gate-worker");
        let job = queued(dir, &[]);
        run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
        assert_eq!(
            run(&env, gate_worker::RECOVER, "0"),
            Ok("slot 0 recovered".into())
        );
        assert_eq!(names(&gate.join("inbox")).len(), 1);
        assert!(names(&gate.join("claimed/0")).is_empty());

        run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
        assert_eq!(
            run(&env, gate_worker::DISCARD, &slot_job(&job)),
            Ok(format!("slot 0 dropped {REPO}.feature.abc123"))
        );
        assert!(names(&gate.join("inbox")).is_empty() && names(&gate.join("claimed/0")).is_empty());
        let again = run(&env, gate_worker::DISCARD, &slot_job(&job)).unwrap_err();
        assert!(
            again.contains("does not hold") && again.ends_with("refused"),
            "{again}"
        );
        let phases: Vec<String> = said
            .lock()
            .unwrap()
            .iter()
            .filter_map(|s| s.rsplit(' ').next().map(String::from))
            .collect();
        assert_eq!(
            phases,
            ["\"claimed\"", "\"queued\"", "\"claimed\"", "\"dropped\""]
        );
    }

    #[test_id(ty2rx6i)]
    #[test]
    fn a_red_gates_whole_output_is_kept_beside_the_queue() {
        let root = testkit::TempDir::new("git-gate-output");
        let dir = root.path();
        let env = env(dir, &Arc::default());
        let job = queued(dir, &[]);
        run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
        let out = "building\ngate: VERDICT=FAIL suite=unit\n";
        let kept = run(&env, gate_worker::RETAIN_OUTPUT, &ended(dir, &job, 1, out)).unwrap();
        assert!(
            kept.starts_with(&dir.join("gate-worker/output").display().to_string()),
            "{kept}"
        );
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), out);
    }

    #[test_id(tm61j1t)]
    #[test]
    fn a_landing_the_queue_refuses_base_moved_answers_the_base_the_rebuilt_round_records() {
        let root = testkit::TempDir::new("git-land-base-moved");
        let mut env = env(root.path(), &Arc::default());
        let asked: Said = Arc::default();
        let landed = asked.clone();
        env.round_land = Box::new(move |_, repo, batch| {
            landed
                .lock()
                .unwrap()
                .push(format!("queue round land {batch} {}", repo.name));
            Ok(batcher_cut::io::LandRun {
                outcome: batcher_cut::io::LandOutcome::Refused,
                refusal: "base moved: rebuilt on base7".into(),
                code: Some(batcher_cut::io::LAND_BASE_MOVED_EXIT),
            })
        });
        env.rounds = Box::new(|repo| {
            assert_eq!(repo, REPO);
            Ok(vec![batcher_cut::io::OpenRound {
                id: "round-1".into(),
                base: "base7".into(),
                ..Default::default()
            }])
        });
        let leg = bl::Leg {
            repo: REPO.into(),
            batch: "round-1".into(),
            ..Default::default()
        };
        let said = run(&env, bl::LAND, &leg_of(&leg)).unwrap();
        let landed: bl::Landed = serde_json::from_str(&said).unwrap();
        assert_eq!(
            landed,
            bl::Landed {
                base_moved: Some("base7".into()),
                ..Default::default()
            }
        );
        assert_eq!(
            *asked.lock().unwrap(),
            [format!("queue round land round-1 {REPO}")]
        );
    }

    #[test_id(tldm5dw)]
    #[test]
    fn a_landing_whose_rebuilt_round_cannot_be_read_is_refused_naming_the_round() {
        let root = testkit::TempDir::new("git-land-unread");
        let mut env = env(root.path(), &Arc::default());
        env.round_land = Box::new(|_, _, _| {
            Ok(batcher_cut::io::LandRun {
                outcome: batcher_cut::io::LandOutcome::Refused,
                refusal: "base moved".into(),
                code: Some(batcher_cut::io::LAND_BASE_MOVED_EXIT),
            })
        });
        let leg = bl::Leg {
            repo: REPO.into(),
            batch: "round-1".into(),
            ..Default::default()
        };
        let why = run(&env, bl::LAND, &leg_of(&leg)).unwrap_err();
        assert_eq!(
            why,
            "round round-1 was refused base-moved and its record carries no base: no store here"
        );
    }

    #[test_id(t7mhf7r)]
    #[test]
    fn a_certify_legs_output_is_kept_under_the_run_dirs_rounds() {
        let root = testkit::TempDir::new("git-keep-output");
        let env = env(root.path(), &Arc::default());
        let leg = bl::Leg {
            repo: REPO.into(),
            key: "run/rounds/certify-round-1.out".into(),
            why: "gate: VERDICT=FAIL suite=unit\n".into(),
            ..Default::default()
        };
        assert_eq!(
            run(&env, bl::KEEP_CERTIFY_OUTPUT, &leg_of(&leg)),
            Ok("{}".into())
        );
        let kept = root.path().join("rounds/certify-round-1.out");
        assert_eq!(std::fs::read_to_string(kept).unwrap(), leg.why);
    }

    #[test_id(tm96hm2)]
    #[test]
    fn a_pause_ask_goes_through_the_delivery_and_its_refusal_is_the_effects() {
        let root = testkit::TempDir::new("git-pause-ask");
        let mut env = env(root.path(), &Arc::default());
        assert_eq!(run(&env, bl::PAUSE_ASK, "{}"), Err("no mail here".into()));
        env.send_ask = Box::new(|input| Ok(format!("asked {input}")));
        assert_eq!(run(&env, bl::PAUSE_ASK, "{}"), Ok("asked {}".into()));
    }

    #[test_id(t4cjeop)]
    #[test]
    fn a_forge_batch_for_an_unregistered_repo_is_refused_before_any_forge_call() {
        let root = testkit::TempDir::new("git-forge-unregistered");
        let env = env(root.path(), &Arc::default());
        let leg = bl::Leg {
            repo: "elsewhere".into(),
            ..Default::default()
        };
        for effect in [bf::ARM, bf::BATCH_OPEN, bf::SHOTS] {
            assert_eq!(
                run(&env, effect, &leg_of(&leg)),
                Err("elsewhere: the registry has no row for it".into()),
                "{effect}"
            );
        }
    }

    #[test_id(tg35hi6)]
    #[test]
    fn a_section_read_or_publish_with_no_pool_config_is_refused_with_the_loaders_reason() {
        let root = testkit::TempDir::new("git-roundvm");
        let env = env(root.path(), &Arc::default());
        for effect in [roundvm_section::OBSERVE, roundvm_section::PUBLISH] {
            assert_eq!(
                run(&env, effect, ""),
                Err("no VM pool is configured here".into())
            );
        }
    }

    #[test_id(tpdreyg)]
    #[test]
    fn the_doubles_answers_read_as_an_empty_queue_and_an_hour_with_no_passes() {
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let answer = |e: &str| ours.default_answers.get(e).cloned().unwrap_or_default();
        let queue: gate_worker::Snapshot =
            serde_json::from_str(&answer(gate_worker::OBSERVE)).unwrap();
        assert!(queue.inbox.is_empty() && queue.claimed.is_empty());
        for effect in [roundvm_section::OBSERVE, roundvm_section::PUBLISH] {
            let hour: round_vm::section::Reading = serde_json::from_str(&answer(effect)).unwrap();
            assert_eq!(hour.passes, 0);
        }
    }

    #[test_id(tktbaav)]
    #[test]
    fn the_doubles_answer_to_each_batcher_effect_reads_as_what_its_decider_reads() {
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let answer = |e: &str| ours.default_answers.get(e).cloned().unwrap_or_default();
        let reads = |e: &str| -> Result<(), serde_json::Error> {
            let a = answer(e);
            match e {
                bl::OBSERVE => serde_json::from_str::<bl::Snapshot>(&a).map(drop),
                bl::ASSEMBLE => serde_json::from_str::<bl::Assembled>(&a).map(drop),
                bl::ROUND_OPEN => serde_json::from_str::<bl::Opened>(&a).map(drop),
                bl::LAND => serde_json::from_str::<bl::Landed>(&a).map(drop),
                bl::PROMOTE => serde_json::from_str::<bl::Promoted>(&a).map(drop),
                bf::OBSERVE => serde_json::from_str::<bf::Snapshot>(&a).map(drop),
                bf::BATCH_OPEN => serde_json::from_str::<bf::Opened>(&a).map(drop),
                _ => serde_json::from_str::<serde_json::Value>(&a).map(drop),
            }
        };
        let batchers: Vec<&String> = ours
            .effects
            .iter()
            .filter(|e| e.starts_with("batcher."))
            .collect();
        assert_eq!(batchers.len(), 40);
        for e in batchers {
            assert!(reads(e).is_ok(), "{e}: {:?}", answer(e));
        }
    }

    #[test_id(thhj2ft)]
    #[test]
    fn the_effects_the_declaration_names_are_the_table_and_any_other_is_refused_by_name() {
        let root = testkit::TempDir::new("git-declared");
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let mut named: Vec<&str> = ours.effects.iter().map(String::as_str).collect();
        let mut table: Vec<&str> = TABLE.iter().map(|(n, _)| *n).collect();
        named.sort_unstable();
        table.sort_unstable();
        assert_eq!(named, table);
        let other = run(&env(root.path(), &Arc::default()), "unit.start", "").unwrap_err();
        assert!(other.contains("runs no effect"), "{other}");
    }
}
