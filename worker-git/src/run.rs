//! One effect, run whole: the runner each task ran in the scheduler, with the store calls and
//! in-runner refusals it made there.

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
        }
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
