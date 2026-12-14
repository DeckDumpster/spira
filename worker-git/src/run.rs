//! One effect, run whole: the runner each task ran in the scheduler, with the store calls and
//! in-runner refusals it made there.

use crate::steward_change;
use crate::steward_departure;
use crate::steward_upkeep;
use deciders::{
    batcher_forge as bf, batcher_local as bl, publish as pb, queue_step as qs, watch_throughput,
    watch_transitions,
};
use runtime::event::EffectSpec;

use crate::batcher_forge as forge;
use crate::batcher_local as local;
use crate::env::Env;
use crate::roundvm_section;
use crate::watch_skew;
use crate::{gate_worker, landing, publish as publish_edge, queue_step as step_edge, sift};
use deciders::watch_skew as skew_decides;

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
    (gate_worker::RETURN, |env, input| {
        gate_worker::return_claim(&env.gate(), input)
    }),
    (gate_worker::CANCEL, |env, input| {
        gate_worker::cancel(&env.gate(), input)
    }),
    (gate_worker::WITHDRAW, |env, input| {
        gate_worker::withdraw(&env.gate(), input)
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
    (sift::OBSERVE, |env, input| {
        sift::observe(&env.sift(), input)
    }),
    (sift::FETCH_BASE, |env, input| {
        sift::fetch_base(&env.refs, input)
    }),
    (sift::SEND_BACK, |env, input| {
        sift::send_back(&env.sift(), input, deadline(sift::ACTS, sift::SEND_BACK))
    }),
    (sift::RECORD_PASS, |env, input| {
        sift::record_pass(&env.sift(), input, deadline(sift::ACTS, sift::RECORD_PASS))
    }),
    (landing::OBSERVE, |env, input| landing::observe(env, input)),
    (landing::FETCH, |env, input| {
        landing::fetch(&env.refs, input)
    }),
    (landing::DELIVER_PR_MERGED, |_, input| {
        landing::deliver_pr_merged(input)
    }),
    (landing::DELIVER_BY_CONTENT, |_, input| {
        landing::deliver_by_content(input)
    }),
    (landing::REOPEN, |_, input| landing::reopen(input)),
    (landing::EVENT, |env, input| landing::event(env, input)),
    (landing::ASK, |env, input| {
        landing::ask(&(env.concierge_mail)()?, input)
    }),
    (landing::REBASE, |env, input| {
        landing::rebase_branch(&env.refs, input)
    }),
    (landing::CONFINE, |_, input| landing::confine(input)),
    (landing::FORCE_PUSH, |env, input| {
        landing::force_push(&env.refs, input)
    }),
    (landing::PR_CREATE, |_, input| landing::pr_create(input)),
    (landing::PR_AUTOMERGE, |_, input| {
        landing::pr_automerge(input)
    }),
    (pb::OBSERVE, |env, input| {
        publish(env, pb::OBSERVE, input, publish_edge::observe)
    }),
    (pb::PUSH_BRANCH, |env, input| {
        publish(env, pb::PUSH_BRANCH, input, publish_edge::push_branch)
    }),
    (pb::PUSH_FORGE, |env, input| {
        publish(env, pb::PUSH_FORGE, input, publish_edge::push_forge)
    }),
    (pb::PR_CREATE, |env, input| {
        publish(env, pb::PR_CREATE, input, publish_edge::pr_create)
    }),
    (pb::PR_CLOSE, |env, input| {
        publish(env, pb::PR_CLOSE, input, publish_edge::pr_close)
    }),
    (pb::CANCEL_RUNS, |env, input| {
        publish(env, pb::CANCEL_RUNS, input, publish_edge::cancel_runs)
    }),
    (pb::RETIRE, |env, input| {
        publish(env, pb::RETIRE, input, publish_edge::retire)
    }),
    (pb::RERUN, |env, input| {
        publish(env, pb::RERUN, input, publish_edge::rerun)
    }),
    (pb::RECORD, |env, input| {
        publish(env, pb::RECORD, input, publish_edge::record)
    }),
    (pb::SETTLE, |env, input| {
        publish(env, pb::SETTLE, input, publish_edge::settle)
    }),
    (pb::START_CI, |env, input| {
        publish(env, pb::START_CI, input, publish_edge::start_ci)
    }),
    (qs::OBSERVE, |env, input| {
        step(env, qs::OBSERVE, input, step_edge::observe)
    }),
    (qs::FORGE_READ, |env, input| {
        step(env, qs::FORGE_READ, input, step_edge::forge_read)
    }),
    (qs::PUSH, |env, input| {
        step(env, qs::PUSH, input, step_edge::push)
    }),
    (qs::LAND, |env, input| {
        step(env, qs::LAND, input, step_edge::land)
    }),
    (qs::PR_CLOSE, |env, input| {
        step(env, qs::PR_CLOSE, input, step_edge::pr_close)
    }),
    (qs::CANCEL_RUNS, |env, input| {
        step(env, qs::CANCEL_RUNS, input, step_edge::cancel_runs)
    }),
    (qs::RERUN, |env, input| {
        step(env, qs::RERUN, input, step_edge::rerun)
    }),
    (qs::JUDGEMENT, |env, input| {
        step(env, qs::JUDGEMENT, input, step_edge::judgement)
    }),
    (qs::EJECT, |env, input| {
        step(env, qs::EJECT, input, step_edge::eject)
    }),
    (qs::RECONCILE, |env, input| {
        step(env, qs::RECONCILE, input, step_edge::reconcile)
    }),
    (qs::SWEEP, |env, input| {
        step(env, qs::SWEEP, input, step_edge::sweep)
    }),
    (qs::RECORD, |env, input| {
        step(env, qs::RECORD, input, step_edge::record)
    }),
    (skew_decides::OBSERVE, |_, _| watch_skew::observe()),
    (skew_decides::REFRESH, |_, input| watch_skew::refresh(input)),
    (skew_decides::ESCALATE, |_, input| {
        watch_skew::escalate(input)
    }),
    (skew_decides::LOG, |_, input| watch_skew::log(input)),
    (deciders::watch_ci_spill::OBSERVE, |env, input| {
        crate::ci_spill::observe(&env.repo_map, &env.home_repo, input)
    }),
    (steward_change::OBSERVE, steward_observe),
    (steward_change::ACT, steward_act),
    (steward_departure::OBSERVE, |env, _| {
        steward_departure::observe(env)
    }),
    (steward_departure::ACT, steward_departure::act),
    (steward_upkeep::OBSERVE, upkeep_observe),
    (steward_upkeep::ACT, upkeep_act),
    (watch_throughput::OBSERVE, |env, input| {
        env.alerted.throughput_snapshot(input)
    }),
    (watch_throughput::CLEAR, |env, input| {
        env.alerted.clear_round_records(input)
    }),
    (watch_transitions::OBSERVE, |env, input| {
        env.alerted.transitions_snapshot(input)
    }),
    (watch_transitions::LOG_APPEND, |_, input| {
        crate::transitions::log_append(&crate::transitions::pinned()?, input)
    }),
    (watch_transitions::UNANSWERED, |_, input| {
        crate::transitions::unanswered_run(input)
    }),
];

/// steward-change's observe over the program's store, checkouts and git, at the program's time.
fn steward_observe(env: &Env, input: &str) -> Result<String, String> {
    let asked: steward_change::Asked = serde_json::from_str(input).unwrap_or_default();
    steward_change::looking(env, |at| steward_change::observe(&asked, at))
}

/// steward-change's act: files the owed pass or records the landing, and counts the landing.
fn steward_act(env: &Env, input: &str) -> Result<String, String> {
    let action: steward_change::Action =
        serde_json::from_str(input).map_err(|e| format!("steward-change input: {e}"))?;
    let sink = spira_otel::metrics::MetricsSink::for_component(
        spira_config::process::metrics_endpoint().as_deref(),
        steward_change::NAME,
    );
    steward_change::looking(env, |at| {
        steward_change::act(&action, at, &|product, captures| {
            steward_change::count_landed(&sink, product, captures)
        })
    })
}

/// Runs `with` over a look at the program's store, checkouts and git, at the program's time.
fn upkeeping<T>(
    env: &Env,
    with: impl FnOnce(&steward_upkeep::Looking) -> Result<T, String>,
) -> Result<T, String> {
    let bound = spira_config::bounded::CALL_TIMEOUT_SECS
        .parse()
        .map(std::time::Duration::from_secs)
        .map_err(|e| format!("CALL_TIMEOUT_SECS: {e}"))?;
    let git = |dir: &std::path::Path, args: &[&str]| env.git(dir, args, bound);
    with(&steward_upkeep::Looking {
        lc: &env.lc,
        run: &env.run_dir,
        home_repo: &env.home_repo,
        repo_of: &*env.checkout_of,
        git: &git,
        send: &*env.send_amendment,
        now_secs: (env.clock.now_ms() / 1000) as i64,
    })
}

/// steward-upkeep's observe: the brief of each landed repository against its landing ref's head.
fn upkeep_observe(env: &Env, input: &str) -> Result<String, String> {
    let asked: steward_upkeep::Asked = serde_json::from_str(input).unwrap_or_default();
    upkeeping(env, |at| steward_upkeep::observe(&asked, at))
}

/// steward-upkeep's act: one amendment ask, the steward session, or the pass's settle.
fn upkeep_act(env: &Env, input: &str) -> Result<String, String> {
    let action: steward_upkeep::Action =
        serde_json::from_str(input).map_err(|e| format!("steward-upkeep input: {e}"))?;
    let sink = spira_otel::metrics::MetricsSink::for_component(
        spira_config::process::metrics_endpoint().as_deref(),
        steward_upkeep::NAME,
    );
    upkeeping(env, |at| steward_upkeep::act(&action, at, &sink))
}

/// The deadline `acts` gives `effect`: the one the scheduler sent it under.
fn deadline(acts: &[(&str, u64)], effect: &str) -> u64 {
    acts.iter()
        .find(|(n, _)| *n == effect)
        .map_or(runtime::programs::DEADLINE_MAX_MS, |(_, ms)| *ms)
}

type Edge = fn(&Env, &str, &EffectSpec) -> Result<String, String>;

/// One of publish's runners on the effect `name` asked with `input`.
fn publish(env: &Env, name: &str, input: &str, runner: Edge) -> Result<String, String> {
    runner(env, name, &spec(pb::ACTS, name, input))
}

/// One of queue.step's runners on the effect `name` asked with `input`.
fn step(env: &Env, name: &str, input: &str, runner: Edge) -> Result<String, String> {
    runner(env, name, &spec(qs::ACTS, name, input))
}

fn spec(acts: &[(&str, u64)], name: &str, input: &str) -> EffectSpec {
    EffectSpec::keyed(name, name, input, deadline(acts, name))
}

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
            bead_state: Box::new(|_| Ok(None)),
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
            send_amendment: Box::new(|_| Err("no mail here".into())),
            concierge_mail: Box::new(|| Err("no mail here".into())),
            raise_alarm: Box::new(|_| Err("no incident here".into())),
            clear_alarm: Box::new(|_| Err("no incident here".into())),
            queue_dir: run.join("queue"),
            lc_socket: run.join("no-store.sock"),
            registry: Box::new(|| {
                Ok(spira_config::repos::Registry::new(
                    Some(&format!("{REPO}|{CHECKOUT}|queue.local|local/main\n")),
                    &Default::default(),
                    Path::new("no-home"),
                ))
            }),
            forge: Box::new(|_, verb, _, _| Err(format!("no forge here for {verb}"))),
            batches_on_store: false,
            publish_kept: Default::default(),
            repo_map: run.join("repos"),
            home_repo: REPO.into(),
            checkout_of: Box::new(|repo| {
                Ok((repo == REPO).then(|| (CHECKOUT.into(), "local/main".to_string())))
            }),
            alerted: crate::alerted::Alerted::new(task_kernel::world::World {
                run_dir: run.to_path_buf(),
                ..Default::default()
            }),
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

    /// Every command, answered with success and no output.
    struct Obliging(Said);

    impl Proc for Obliging {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            self.0
                .lock()
                .unwrap()
                .push(format!("{} {}", spec.prog, spec.args.join(" ")));
            Ok(ProcOutput {
                code: Some(0),
                stdout: vec![],
                stderr: vec![],
            })
        }
    }

    /// git in the checkout of `app`, whose tip `TIP` is ahead of `BASE` on `local/main` and
    /// changes `cli/main.rs`, with a brief at the tip that lists `cli/`.
    struct Ahead;

    const TIP: &str = "tip1";
    const BASE: &str = "base0";

    impl Proc for Ahead {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            let asked = spec.args.join(" ");
            let brief = format!("show {TIP}:.spira/product.md");
            let out = match asked.strip_prefix(&format!("-C {CHECKOUT} ")) {
                Some(a) if a == format!("ls-tree --name-only {TIP} -- .spira/product.md") => {
                    ".spira/product.md\n".to_string()
                }
                Some(a) if a == brief => "## Surfaces\n- Cli: served by `cli/`\n".to_string(),
                Some(a) if a == format!("merge-base local/main {TIP}") => format!("{BASE}\n"),
                Some(a) if a == format!("diff --name-only --no-renames {BASE}..{TIP}") => {
                    "cli/main.rs\n".to_string()
                }
                _ => return Err(format!("no such git read: {asked}")),
            };
            Ok(ProcOutput {
                code: Some(0),
                stdout: out.into_bytes(),
                stderr: vec![],
            })
        }
    }

    /// The store: `sp-sub` is a P1 item of `app` with no steward facts.
    struct Store;

    impl spira_store::lc_call::Transport for Store {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            let out = match argv.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["content", "show", "sp-sub", "--json"] => {
                    r#"[{"title":"A change","priority":1,"labels":["repo:app"]}]"#
                }
                ["fact", "list", "--ids", "sp-sub", ..] => "[]",
                _ => return Err(format!("no such store read: {argv:?}")),
            };
            Ok(spira_store::lc_call::Reply {
                out: out.into(),
                ..Default::default()
            })
        }
    }

    #[test_id(t8lmhzg)]
    #[test]
    fn a_submitted_tip_ahead_of_the_brief_is_read_through_the_programs_git_as_an_item_owed_a_pass()
    {
        use steward_change::{Asked, Item, Row, Snapshot};
        let root = testkit::TempDir::new("git-steward-observe");
        let mut env = env(root.path(), &Arc::default());
        env.proc = Arc::new(Ahead);
        env.lc = spira_store::lc_call::LcClient::over(Arc::new(Store), true);
        env.pins = Box::new(|k| match k {
            "SPIRA_STEWARD_DEADLINE_SECS" => Ok("3600".into()),
            _ => Err(format!("{k} is not pinned here")),
        });
        let since = NOW_MS / 1000 - 60;
        let asked = Asked {
            flying: vec![Row {
                bead_id: "sp-sub".into(),
                state: "SUBMITTED".into(),
                tip: Some(TIP.into()),
                since: Some(since as i64),
                express: false,
            }],
            ..Asked::default()
        };

        let said = run(
            &env,
            steward_change::OBSERVE,
            &serde_json::to_string(&asked).unwrap(),
        )
        .unwrap();

        let snap: Snapshot = serde_json::from_str(&said).unwrap();
        assert_eq!(
            snap,
            Snapshot {
                items: vec![Item {
                    id: "sp-sub".into(),
                    tip: TIP.into(),
                    base: BASE.into(),
                    repo: REPO.into(),
                    title: "A change".into(),
                    external_ref: String::new(),
                    priority: 1,
                    ready_ms: since * 1000,
                    due_ms: (since + 3600) * 1000,
                    ..Item::default()
                }],
                ..Snapshot::default()
            }
        );
    }

    #[test_id(tl6m4it)]
    #[test]
    fn an_in_flight_row_whose_content_read_fails_is_blind_with_that_reads_error() {
        use steward_change::{Asked, Row};
        let root = testkit::TempDir::new("git-steward-blind");
        let mut env = env(root.path(), &Arc::default());
        env.lc = spira_store::lc_call::LcClient::over(Arc::new(Store), true);
        env.pins = Box::new(|k| match k {
            "SPIRA_STEWARD_DEADLINE_SECS" => Ok("3600".into()),
            _ => Err(format!("{k} is not pinned here")),
        });
        let asked = Asked {
            flying: vec![Row {
                bead_id: "sp-gone".into(),
                state: "SUBMITTED".into(),
                tip: Some(TIP.into()),
                since: Some(0),
                express: false,
            }],
            ..Asked::default()
        };

        let said = run(
            &env,
            steward_change::OBSERVE,
            &serde_json::to_string(&asked).unwrap(),
        )
        .unwrap();

        let snap: serde_json::Value = serde_json::from_str(&said).unwrap();
        let error = snap["blind"][0]["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("no such store read") && error.contains("sp-gone"),
            "{said}"
        );
    }

    /// A store that keeps each write it is asked.
    struct Kept(Arc<std::sync::Mutex<Vec<String>>>);

    impl spira_store::lc_call::Transport for Kept {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: std::time::Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            self.0.lock().unwrap().push(argv.join(" "));
            Ok(spira_store::lc_call::Reply::default())
        }
    }

    #[test_id(tls15az)]
    #[test]
    fn a_landed_item_is_recorded_as_a_fact_through_the_programs_store_by_the_act() {
        let root = testkit::TempDir::new("git-steward-act");
        let kept = Arc::new(std::sync::Mutex::new(vec![]));
        let mut env = env(root.path(), &Arc::default());
        env.lc = spira_store::lc_call::LcClient::over(Arc::new(Kept(kept.clone())), true);
        env.pins = Box::new(|k| match k {
            "SPIRA_STEWARD_DEADLINE_SECS" => Ok("3600".into()),
            _ => Err(format!("{k} is not pinned here")),
        });
        let item = steward_change::Item {
            id: "sp-landed".into(),
            tip: TIP.into(),
            repo: REPO.into(),
            landed: true,
            ..Default::default()
        };
        let action = steward_change::Action::Landed(item);

        let said = run(
            &env,
            steward_change::ACT,
            &serde_json::to_string(&action).unwrap(),
        )
        .unwrap();

        assert_eq!(said, "done");
        let wrote = kept.lock().unwrap().clone();
        assert_eq!(wrote.len(), 1, "{wrote:?}");
        assert!(
            wrote[0].starts_with("fact add sp-landed --kind")
                && wrote[0].ends_with(&format!("--actor steward-change --cause {TIP} captures=no")),
            "{wrote:?}"
        );
    }

    #[test_id(t6jmcnv)]
    #[test]
    fn a_green_publish_pr_is_settled_by_pushing_its_head_closing_it_and_removing_its_records() {
        let root = testkit::TempDir::new("git-publish-settle");
        let pushed: Said = Arc::default();
        let forged: Said = Arc::default();
        let mut env = env(root.path(), &Arc::default());
        env.proc = Arc::new(Obliging(pushed.clone()));
        let asked = forged.clone();
        env.forge = Box::new(move |dir, verb, args, _| {
            asked
                .lock()
                .unwrap()
                .push(format!("{} {verb} {}", dir.display(), args.join(" ")));
            let out = match verb {
                "pr-state" => "open\n",
                "check-status" => "green\n",
                _ => "",
            };
            Ok(::forge::client::Reply {
                code: 0,
                out: out.into(),
                err: String::new(),
            })
        });
        let records = env.queue_dir.join(REPO);
        std::fs::create_dir_all(&records).unwrap();
        std::fs::write(
            records.join("publish"),
            "pr=42\nhead=h1\nbase=b0\nbranch=spira/publish/7\nremote=forge\nforge_branch=main\n",
        )
        .unwrap();
        for f in ["publish-red-streak", "publish-fault-retries", "batch"] {
            std::fs::write(records.join(f), "1\n").unwrap();
        }
        let phase = |phase: &str| {
            serde_json::json!({"repo": REPO, "pr": 42, "head": "h1", "record": {"phase": phase}})
                .to_string()
        };

        let looked: pb::Looked =
            serde_json::from_str(&run(&env, pb::SETTLE, &phase(pb::LOOK)).unwrap()).unwrap();
        assert_eq!(
            (looked.pr_state.trim(), looked.status.trim()),
            ("open", "green"),
            "{looked:?}"
        );
        assert!(pushed.lock().unwrap().is_empty(), "a look merges nothing");
        let said = run(&env, pb::SETTLE, &phase(pb::MERGE)).unwrap();

        let settled: pb::Settled = serde_json::from_str(&said).unwrap();
        assert!(settled.settled && settled.why.is_empty(), "{said}");
        assert_eq!(
            *pushed.lock().unwrap(),
            [format!("git -C {CHECKOUT} push forge h1:refs/heads/main")]
        );
        assert_eq!(
            *forged.lock().unwrap(),
            [
                format!("{CHECKOUT} pr-state 42"),
                format!("{CHECKOUT} check-status 42 spira/publish/7"),
                format!("{CHECKOUT} pr-close 42"),
            ]
        );
        assert_eq!(names(&records), ["batch", "lock"]);
        let log = std::fs::read_to_string(root.path().join("landing.log")).unwrap();
        assert!(
            log.contains("QUEUE PUBLISH_GREEN") && log.contains("pr=42 head=h1"),
            "{log}"
        );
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

    fn in_state(mut env: Env, state: &'static str) -> Env {
        env.bead_state = Box::new(move |_| Ok(Some(state.to_string())));
        env
    }

    fn gate_running(run: &Path, bead: &str) {
        let mut r = gate::machine::Run::new(bead, "feature", REPO);
        r.record(gate::machine::GateState::Queued, "q", 1).unwrap();
        gate::machine::save(run, &r).unwrap();
    }

    #[test_id(t32bwbs)]
    #[test]
    fn a_sent_back_beads_queued_job_is_dropped_and_its_running_gate_is_asked_to_cancel() {
        let root = testkit::TempDir::new("git-gate-withdraw");
        let dir = root.path();
        let said: Said = Arc::default();
        let env = in_state(env(dir, &said), "REWORK");
        let job = queued(dir, &[]);
        assert!(run(&env, gate_worker::WITHDRAW, "sp-red").is_ok());
        assert!(names(&dir.join("gate-worker/inbox")).is_empty());
        assert!(said
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.starts_with("say gate/") && s.ends_with("\"dropped\"")));

        assert!(GateQueue::new(dir).enqueue(&job).unwrap());
        run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
        let early = run(&env, gate_worker::WITHDRAW, "sp-red").unwrap_err();
        assert!(early.contains("no gate run"), "{early}");
        gate_running(dir, "sp-red");
        run(&env, gate_worker::WITHDRAW, "sp-red").unwrap();
        assert!(gate::machine::cancel_requested(dir, "sp-red"));
    }

    #[test_id(tfeldl3)]
    #[test]
    fn a_claimed_file_its_slot_does_not_hold_goes_back_to_the_inbox_and_stops_counting_as_running()
    {
        let root = testkit::TempDir::new("git-gate-stray");
        let dir = root.path();
        let said: Said = Arc::default();
        let env = env(dir, &said);
        let own = queued(dir, &[]);
        let mut stray = Job::new("other", "feature", "sp-stray", "def456", false);
        stray.queued = own.queued + 1;
        let q = GateQueue::new(dir);
        assert!(q.enqueue(&stray).unwrap());
        run(&env, gate_worker::CLAIM, &slot_job(&own)).unwrap();
        run(
            &env,
            gate_worker::CLAIM,
            &serde_json::to_string(&gate_worker::SlotJob {
                slot: 0,
                job: gate_worker::task_job(&stray),
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(q.running_by_repo().get("other"), Some(&1));
        let input = serde_json::to_string(&gate_worker::SlotJob {
            slot: 0,
            job: gate_worker::task_job(&stray),
        })
        .unwrap();
        run(&env, gate_worker::RETURN, &input).unwrap();
        let inbox = names(&dir.join("gate-worker/inbox"));
        let held = names(&dir.join("gate-worker/claimed/0"));
        assert!(
            inbox.len() == 1 && inbox[0].starts_with("other."),
            "{inbox:?}"
        );
        assert!(held.len() == 1 && held[0].starts_with(REPO), "{held:?}");
        assert_eq!(q.running_by_repo().get("other"), None);
        assert!(said
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("sp-stray") && s.ends_with("\"queued\"")));
        assert!(run(&env, gate_worker::RETURN, &input).is_err());
    }

    #[test_id(t52votj)]
    #[test]
    fn a_bead_not_in_rework_keeps_its_gate_when_a_stale_send_back_is_heard() {
        let root = testkit::TempDir::new("git-gate-keeps");
        let dir = root.path();
        let said: Said = Arc::default();
        let env = in_state(env(dir, &said), "SUBMITTED");
        let job = queued(dir, &[]);
        run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
        gate_running(dir, "sp-red");
        run(&env, gate_worker::WITHDRAW, "sp-red").unwrap();
        assert!(!gate::machine::cancel_requested(dir, "sp-red"));
        assert_eq!(names(&dir.join("gate-worker/claimed/0")).len(), 1);
    }

    #[test_id(tkk44hq)]
    #[test]
    fn a_gate_cancelled_by_a_send_back_files_no_verdict_for_a_later_submission_of_the_tip_to_find()
    {
        let root = testkit::TempDir::new("git-gate-cancelled-filing");
        let dir = root.path();
        let said: Said = Arc::default();
        let job = queued(dir, &[]);
        let out = "gate: VERDICT=NO_VERDICT reason=cancelled branch=feature repo=r suite=-\n";
        for (state, kept) in [("REWORK", false), ("SUBMITTED", true)] {
            let env = in_state(env(dir, &said), state);
            run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
            run(&env, gate_worker::COMPLETE, &ended(dir, &job, 75, out)).unwrap();
            let q = GateQueue::new(dir);
            assert_eq!(
                q.peek_done(REPO, "feature", "abc123").is_some(),
                kept,
                "{state}"
            );
            drop(q.take_done(REPO, "feature", "abc123"));
            assert!(q.enqueue(&job).unwrap());
        }
    }

    #[test_id(t7wxi2u)]
    #[test]
    fn a_gate_cancelled_for_a_host_round_is_queued_again_as_it_was_with_no_verdict_filed() {
        let root = testkit::TempDir::new("git-gate-host-round");
        let dir = root.path();
        let said: Said = Arc::default();
        let out = "gate: VERDICT=NO_VERDICT reason=host-round branch=feature repo=r suite=-\n";
        let job = Job::new(REPO, "feature", "sp-red", "abc123", true).with_priority(1);
        let q = GateQueue::new(dir);
        assert!(q.enqueue(&job).unwrap());
        for (state, queued) in [("SUBMITTED", vec![job.clone()]), ("REWORK", vec![])] {
            let env = in_state(env(dir, &said), state);
            run(&env, gate_worker::CLAIM, &slot_job(&job)).unwrap();
            run(&env, gate_worker::COMPLETE, &ended(dir, &job, 75, out)).unwrap();
            assert_eq!(q.peek_done(REPO, "feature", "abc123"), None, "{state}");
            assert_eq!(q.queued(), queued, "{state}");
            assert!(names(&dir.join("gate-worker/claimed/0")).is_empty());
        }
        assert!(!said.lock().unwrap().iter().any(|s| s.starts_with("hold ")));

        assert!(run(
            &in_state(env(dir, &said), "SUBMITTED"),
            gate_worker::CANCEL,
            &slot_job(&job)
        )
        .is_err());
        gate_running(dir, "sp-red");
        run(&env(dir, &said), gate_worker::CANCEL, &slot_job(&job)).unwrap();
        assert_eq!(
            gate::machine::cancel_cause(dir, "sp-red"),
            Some(gate::machine::HOST_ROUND)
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

    #[test_id(t6ai04r)]
    #[test]
    fn landings_ask_runs_through_the_table_and_a_mail_that_cannot_open_is_its_refusal() {
        let root = testkit::TempDir::new("git-landing-ask");
        let env = env(root.path(), &Arc::default());
        assert_eq!(run(&env, landing::ASK, "{}"), Err("no mail here".into()));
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

    #[test_id(texdxdq)]
    #[test]
    fn the_doubles_answer_to_each_watcher_observe_reads_as_its_tasks_snapshot_and_skews_asks_for_nothing(
    ) {
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let answer = |e: &str| ours.default_answers.get(e).cloned().unwrap_or_default();
        let reads = |e: &str| -> Result<(), serde_json::Error> {
            let a = answer(e);
            match e {
                skew_decides::OBSERVE => {
                    serde_json::from_str::<skew_decides::Snapshot>(&a).map(drop)
                }
                deciders::watch_ci_spill::OBSERVE => {
                    serde_json::from_str::<deciders::watch_ci_spill::Snapshot>(&a).map(drop)
                }
                steward_change::OBSERVE => {
                    serde_json::from_str::<steward_change::Snapshot>(&a).map(drop)
                }
                steward_departure::OBSERVE => {
                    serde_json::from_str::<steward_departure::Snapshot>(&a).map(drop)
                }
                steward_upkeep::OBSERVE => {
                    serde_json::from_str::<steward_upkeep::Snapshot>(&a).map(drop)
                }
                watch_throughput::OBSERVE => {
                    serde_json::from_str::<watch_throughput::Snapshot>(&a).map(drop)
                }
                watch_transitions::OBSERVE => {
                    serde_json::from_str::<watch_transitions::Snapshot>(&a).map(drop)
                }
                other => panic!("{other} is not an observe"),
            }
        };
        for e in [
            skew_decides::OBSERVE,
            deciders::watch_ci_spill::OBSERVE,
            steward_change::OBSERVE,
            steward_departure::OBSERVE,
            steward_upkeep::OBSERVE,
            watch_throughput::OBSERVE,
            watch_transitions::OBSERVE,
        ] {
            assert!(reads(e).is_ok(), "{e}: {:?}", answer(e));
        }
        let quiet: skew_decides::Snapshot =
            serde_json::from_str(&answer(skew_decides::OBSERVE)).unwrap();
        let config = skew_decides::Config {
            releases: "rel".into(),
            release_repo: "file:releases".into(),
            gh_intake_repo: "intake/repo".into(),
            gh: "gh".into(),
            run: "run".into(),
            queue_dir: "q".into(),
        };
        let (_, acts) = skew_decides::decide(&Default::default(), &quiet, 0, &config);
        assert!(acts.is_empty(), "{acts:?}");
    }

    #[test_id(twbnz1p)]
    #[test]
    fn the_doubles_answer_to_each_landing_chain_effect_reads_as_what_its_task_reads() {
        let declared = runtime::programs::declared(&testkit::manifest_dir().join("..")).unwrap();
        let ours = declared.iter().find(|d| d.program == crate::NAME).unwrap();
        let answer = |e: &str| ours.default_answers.get(e).cloned().unwrap_or_default();
        let reads = |e: &str| -> Result<(), serde_json::Error> {
            let a = answer(e);
            match e {
                sift::OBSERVE => serde_json::from_str::<sift::Snapshot>(&a).map(drop),
                landing::OBSERVE => serde_json::from_str::<landing::Snapshot>(&a).map(drop),
                pb::OBSERVE => serde_json::from_str::<pb::Snapshot>(&a).map(drop),
                pb::SETTLE => serde_json::from_str::<pb::Settled>(&a).map(drop),
                qs::OBSERVE => serde_json::from_str::<qs::Snapshot>(&a).map(drop),
                qs::FORGE_READ => serde_json::from_str::<qs::ForgeAnswer>(&a).map(drop),
                _ => serde_json::from_str::<serde_json::Value>(&a).map(drop),
            }
        };
        let chain: Vec<&String> = ours
            .effects
            .iter()
            .filter(|e| {
                ["sift.", "landing.", "publish.", "queue.step."]
                    .iter()
                    .any(|t| e.starts_with(t))
            })
            .collect();
        for moved in [sift::FETCH_BASE, landing::FETCH, pb::SETTLE, qs::PUSH] {
            assert!(chain.iter().any(|e| *e == moved), "{moved} is not declared");
        }
        for e in chain {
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
