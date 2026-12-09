//! Family A, loop core, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.
//!
//! Each task's contract (`wiki/projects/spira/designs/tasks/<task>.md`) is its module under
//! `a/`: the handler, its snapshot and carry, its act table and, for a P2 machine, its
//! `state × event → state` table as data.

use super::{Reads, Task};
use crate::Settings;
use std::path::PathBuf;

use super::run_files;

/// The run directory files the watchdog and the reconciler rewrite on their own cadence, none of which a row declaring the run directory decides from.
pub fn idle_writes(s: &Settings) -> Vec<PathBuf> {
    vec![s.world.run_dir.join(watchdog::RESTARTS_FILE)]
}

pub mod kit;

pub use tasks_sentinel::{
    gate_worker, sentinel_call, sentinel_pass, sift, submission_provision, sweep_target, view_reads,
};

pub mod batcher_forge;
pub mod batcher_local;
pub mod landing;
pub mod publish;
pub mod queue_step;

impl tasks_sentinel::Host for crate::Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn metrics_endpoint(&self) -> Option<&str> {
        self.world.metrics_endpoint.as_deref()
    }

    fn units(&self) -> Option<&dyn runtime::units::Units> {
        self.units.as_deref()
    }

    fn refs(&self) -> &spira_pub::refs::RefBus {
        &self.refs
    }

    fn say_stop(&self, said: (String, Option<serde_json::Value>)) {
        self.dial.say_stop(said)
    }

    fn vm_state_dir(&self) -> Option<&std::path::Path> {
        self.vm_pool.as_ref().map(|p| p.state_dir.as_path())
    }

    fn gate_say(&self) -> landing_pass::gateq::Say {
        crate::Effects::gate_say(self)
    }

    fn tower(&self) -> &sentinel::tower::Carry {
        &self.tower
    }

    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry {
        crate::held_inputs::held_registry(run, "sentinel", std::env::vars().collect(), home)
    }

    fn unit(&self, spec: &runtime::event::EffectSpec) -> Result<String, String> {
        crate::Effects::unit(self, spec)
    }

    fn watch_track(&self, input: &str) {
        crate::Effects::watch_track(self, input)
    }

    fn reload_source(&self, source: &str) -> Result<String, String> {
        super::g::submission::reload(source)
    }
}

/// What the composition drives of `gate.worker`: a claim on a queued job, said on `gate/<repo>/<bead>`.
pub fn gate_worker_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    use tasks_sentinel::gate_worker;
    vec![Declared {
        delivers: Delivery::Topic {
            family: "gate/<repo>/<bead>",
            sample: "gate/probe/sp-probe",
        },
        drive: |hosted, drive| {
            let job =
                landing_pass::gateq::Job::new("probe", "spira/sp-probe", "sp-probe", "t1", false);
            landing_pass::gateq::GateQueue::new(&drive.settings.world.run_dir)
                .enqueue(&job)
                .map_err(|e| e.to_string())?;
            run_with(
                hosted,
                gate_worker::CLAIM,
                &gate_worker::SlotJob {
                    slot: 0,
                    job: gate_worker::task_job(&job),
                },
            )
        },
    }]
}

pub fn sentinel_call_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Row {
            family: "call",
            mark: "composition-call",
        },
        drive: |hosted, _| {
            run_with(
                hosted,
                sentinel_call::METRIC,
                &serde_json::json!({ "rune": "composition-call", "result": "ok" }),
            )
        },
    }]
}

pub fn sentinel_pass_declared() -> Vec<crate::compose::Declared> {
    use crate::compose::{run_with, Declared, Delivery};
    vec![Declared {
        delivers: Delivery::Row {
            family: "sentinel-phase",
            mark: "composition-phase",
        },
        drive: |hosted, _| {
            run_with(
                hosted,
                sentinel_pass::PHASE_METRIC,
                &serde_json::json!({ "phase": "composition-phase", "secs": 1 }),
            )
        },
    }]
}

const SENTINEL: &[Task] = tasks_sentinel::Sentinel::<Settings, crate::Effects>::TASKS;

pub static TASKS: &[Task] = &[
    SENTINEL[0],
    SENTINEL[1],
    SENTINEL[2],
    Task {
        name: batcher_local::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["batch-ids/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: batcher_local::BatcherLocal::boot,
        cadence_ms: |_| batcher_local::CADENCE_MS,
        files: |s| {
            [
                super::repo_map_files(s),
                run_files(s),
                super::repo_dirs(|r| s.world.run_dir.join("rounds-pace").join(r)),
                super::repo_dirs(|r| s.world.queue_dir.join(r)),
                vec![
                    s.world.run_dir.join("rounds"),
                    s.world.run_dir.join("worktree"),
                ],
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[],
        topics: &[
            spira_pub::topics::GATE_JOBS,
            super::LAND_REF_TOPICS,
            super::SPIRA_BRANCH_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: batcher_local::EFFECTS,
        runners: {
            use batcher_local::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (FETCH, x::fetch),
                (ASSEMBLE, x::assemble),
                (ROUND_OPEN, x::round_open),
                (CORPUS, x::corpus),
                (STAGE, x::stage),
                (STAGE_TEST, x::stage_test),
                (NOTE_LEFT_OUT, x::note_left_out),
                (EJECT, x::eject),
                (EJECT_GATE_RED, x::eject_gate_red),
                (WITHDRAW, x::withdraw),
                (REBASE_STALE, x::rebase_stale),
                (CERTIFY, x::certify),
                (LC_CERTIFY, x::lc_certify),
                (LAND, x::land),
                (ABANDON, x::abandon),
                (PROMOTE, x::promote),
                (REDRIVE, x::redrive),
                (FILE, x::file),
                (SUPERSEDE_REDS, x::supersede_reds),
                (CLEAR_LANDED, x::clear_landed),
                (PAUSE, x::pause),
                (PAUSE_ASK, x::pause_ask),
                (PAUSE_ALARM, x::pause_alarm),
                (PAUSE_CLEAR, x::pause_clear),
                (KEEP_CERTIFY_OUTPUT, x::keep_certify_output),
                (STOP_SCOPES, x::stop_scopes),
                (IMAGE_BUILD, x::image_build),
                (IMAGE_CLEAN, x::image_clean),
                (IMAGE_REWORK, x::image_rework),
            ]
        },
        keys: &[batcher_local::KEYS],
        build: |s| batcher_local::BatcherLocal::from_settings(s).registration(),
    },
    Task {
        name: batcher_forge::NAME,
        reads: Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: batcher_forge::BatcherForge::boot,
        cadence_ms: |_| batcher_forge::CADENCE_MS,
        files: super::repo_map_files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[super::ALL_REF_TOPICS],
        period: None,
        effects: batcher_forge::EFFECTS,
        runners: {
            use batcher_forge::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (ARM, x::arm),
                (FETCH, x::fetch),
                (ASSEMBLE, x::assemble),
                (WITHDRAW, x::withdraw),
                (SHOTS, x::shots),
                (BATCH_OPEN, x::batch_open),
                (FILE, x::file),
                (VERDICT_WRITE, x::verdict_write),
                (NOTE_LEFT_OUT, x::note_left_out),
            ]
        },
        keys: &[batcher_forge::KEYS],
        build: |s| batcher_forge::BatcherForge::from_settings(s).registration(),
    },
    Task {
        name: queue_step::NAME,
        reads: Reads::Only(&["batches/", "lifecycle/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: queue_step::QueueStep::boot,
        cadence_ms: |_| queue_step::CADENCE_MS,
        files: |s| {
            [
                run_files(s),
                super::repo_map_files(s),
                super::repo_dirs(|r| s.world.queue_dir.join(r)),
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[runtime::ForgeKind::Check, runtime::ForgeKind::PullRequest],
        topics: &[
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: queue_step::EFFECTS,
        runners: {
            use queue_step::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (PUSH, x::push),
                (LAND, x::land),
                (CLOSE_BEAD, x::close_bead),
                (PR_CLOSE, x::pr_close),
                (CANCEL_RUNS, x::cancel_runs),
                (RERUN, x::rerun),
                (JUDGEMENT, x::judgement),
                (EJECT, x::eject),
                (RECONCILE, x::reconcile),
                (SWEEP, x::sweep),
                (FILE_BUG, x::file_bug),
                (NOTIFY, x::notify),
                (RECORD, x::record),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[queue_step::KEYS],
        build: |s| queue_step::QueueStep::from_settings(s).registration(),
    },
    Task {
        name: publish::NAME,
        reads: Reads::Only(&["batches/", "lifecycle/", "planning/", "readiness/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: publish::Publish::boot,
        cadence_ms: |_| publish::MIN_GAP_MS,
        files: |s| {
            [
                run_files(s),
                super::repo_map_files(s),
                super::repo_dirs(|r| s.world.queue_dir.join(r)),
            ]
            .concat()
        },
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest, runtime::ForgeKind::Push],
        topics: &[
            super::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
            spira_pub::topics::STOPS,
        ],
        period: None,
        effects: publish::EFFECTS,
        runners: {
            use publish::{edge as x, *};
            &[
                (OBSERVE, x::observe),
                (PUSH_BRANCH, x::push_branch),
                (PUSH_FORGE, x::push_forge),
                (PR_CREATE, x::pr_create),
                (PR_CLOSE, x::pr_close),
                (CANCEL_RUNS, x::cancel_runs),
                (RETIRE, x::retire),
                (RERUN, x::rerun),
                (RECORD, x::record),
                (NOTIFY, x::notify),
                (SETTLE, x::settle),
                (START_CI, x::start_ci),
                (PR_TOPIC, |e, _, s| e.pr_publish(NAME, &s.input)),
            ]
        },
        keys: &[publish::KEYS],
        build: |s| publish::Publish::from_settings(s).registration(),
    },
    SENTINEL[3],
    SENTINEL[4],
    Task {
        name: landing::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/", "planning/"],
            looks: &["deliveries/", "readiness/", "locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: landing::Landing::boot,
        cadence_ms: |_| landing::CADENCE_MS,
        files: super::repo_map_files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[super::ALL_REF_TOPICS],
        period: None,
        effects: landing::EFFECTS,
        runners: {
            use landing::*;
            &[
                (OBSERVE, |e, _, _| observe(e)),
                (FETCH, |e, _, s| fetch(&e.refs, &s.input)),
                (DELIVER_PR_MERGED, |_, _, s| deliver_pr_merged(&s.input)),
                (DELIVER_BY_CONTENT, |_, _, s| deliver_by_content(&s.input)),
                (REOPEN, |_, _, s| reopen(&s.input)),
                (EVENT, |e, _, s| event(e, &s.input)),
                (NOTE, |_, _, s| note(&s.input)),
                (BUMP_REQUEUE, |_, _, s| bump_requeue(&s.input)),
                (ASK, |e, _, s| ask(e, &s.input)),
                (REBASE, |e, _, s| rebase_branch(&e.refs, &s.input)),
                (CONFINE, |_, _, s| confine(&s.input)),
                (FORCE_PUSH, |e, _, s| force_push(&e.refs, &s.input)),
                (PR_CREATE, |_, _, s| pr_create(&s.input)),
                (PR_AUTOMERGE, |_, _, s| pr_automerge(&s.input)),
            ]
        },
        keys: &[landing::KEYS],
        build: |s| landing::Landing::from_settings(s).registration(),
    },
    SENTINEL[5],
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tadnlcs)]
    #[test]
    fn the_sentinel_group_sits_in_the_table_in_the_order_it_is_registered_by_position() {
        let at = |i: usize| {
            TASKS
                .iter()
                .position(|t| t.name == SENTINEL[i].name)
                .unwrap()
        };
        let names: Vec<&str> = SENTINEL.iter().map(|t| t.name).collect();
        assert_eq!(
            names,
            [
                sentinel_call::NAME,
                sentinel_pass::NAME,
                sift::NAME,
                sweep_target::NAME,
                gate_worker::NAME,
                submission_provision::NAME,
            ]
        );
        assert!((0..SENTINEL.len() - 1).all(|i| at(i) != at(i + 1)));
        assert_eq!((at(0), at(1), at(2)), (0, 1, 2));
    }

    #[test_id(t46vctj)]
    #[test]
    fn the_host_the_group_runs_on_answers_from_the_effects_world() {
        use tasks_sentinel::Host;
        let mut e = crate::Effects::default();
        e.world.run_dir = "run-dir".into();
        e.world.lc_socket = "lc-socket".into();
        e.world.metrics_endpoint = Some("metrics".into());
        assert_eq!(Host::run_dir(&e), std::path::Path::new("run-dir"));
        assert_eq!(Host::lc_socket(&e), std::path::Path::new("lc-socket"));
        assert_eq!(Host::metrics_endpoint(&e), Some("metrics"));
        assert!(Host::units(&e).is_none() && Host::vm_state_dir(&e).is_none());
    }
    use runtime::event::{FileChanged, StoreChanged, FILE_STREAM, STORE_STREAM};
    use runtime::ports::{Clock, VirtualClock};
    use runtime::{Engine, EventKind, Executor, Outcome};
    use std::sync::Arc;

    fn idle<S: Default + serde::Serialize>() -> String {
        serde_json::to_string(&S::default()).unwrap()
    }

    /// A configured submission source holding a certificate far from renewal: the one answer that leaves the row nothing to look at again.
    fn submission_held() -> String {
        use submission_provision::*;
        let set = || "set".to_string();
        let plan = Plan {
            cert: set(),
            key: set(),
            password_file: set(),
            from: set(),
            addr: set(),
            ..Default::default()
        };
        serde_json::to_string(&Snapshot {
            plan,
            tailnet_ip: Some("100.0.0.1".into()),
            dns_name: Some("box".into()),
            cert_days: Some(RENEW_DAYS + 30),
            ..Default::default()
        })
        .unwrap()
    }

    /// The observe effect of each row with the answer its own tests call idle.
    fn observes() -> Vec<(&'static str, &'static str, String)> {
        vec![
            (
                sentinel_call::NAME,
                sentinel_call::OBSERVE,
                idle::<sentinel_call::Snapshot>(),
            ),
            (
                sentinel_pass::NAME,
                sentinel_pass::OBSERVE,
                idle::<sentinel_pass::Snapshot>(),
            ),
            (sift::NAME, sift::OBSERVE, idle::<sift::Snapshot>()),
            (
                batcher_local::NAME,
                batcher_local::OBSERVE,
                idle::<batcher_local::Snapshot>(),
            ),
            (
                batcher_forge::NAME,
                batcher_forge::OBSERVE,
                idle::<batcher_forge::Snapshot>(),
            ),
            (
                queue_step::NAME,
                queue_step::OBSERVE,
                idle::<queue_step::Snapshot>(),
            ),
            (publish::NAME, publish::OBSERVE, idle::<publish::Snapshot>()),
            (
                sweep_target::NAME,
                sweep_target::OBSERVE,
                idle::<sweep_target::Snapshot>(),
            ),
            (
                gate_worker::NAME,
                gate_worker::OBSERVE,
                idle::<gate_worker::Snapshot>(),
            ),
            (landing::NAME, landing::OBSERVE, idle::<landing::Snapshot>()),
            (
                submission_provision::NAME,
                submission_provision::OBSERVE,
                submission_held(),
            ),
        ]
    }

    struct Rig {
        engine: Engine,
        clock: VirtualClock,
        changes: Arc<runtime::changes::ScriptedChanges>,
        idle: Vec<(&'static str, String)>,
        /// Observes answered per row, by observe effect name.
        observed: std::collections::BTreeMap<&'static str, u64>,
        /// The answer to the next observe of one row, in place of the idle one.
        first: Option<(&'static str, String)>,
    }

    impl Rig {
        fn new(names: &[&str]) -> Rig {
            Rig::first_answer(names, None)
        }

        fn first_answer(names: &[&str], first: Option<(&'static str, String)>) -> Rig {
            let s = crate::settings::fixture();
            let regs: Vec<_> = crate::registrations(&s)
                .into_iter()
                .filter(|r| names.contains(&r.name.as_str()))
                .collect();
            assert_eq!(regs.len(), names.len());
            let clock = VirtualClock::new(0);
            let changes = Arc::new(runtime::changes::ScriptedChanges::default());
            let mut engine =
                Engine::open(runtime::MemJournal::new(), Arc::new(clock.clone()), regs, 1)
                    .unwrap()
                    .with_sweep(60_000, changes.clone());
            changes.set(1);
            let idle = observes()
                .into_iter()
                .filter(|(n, _, _)| names.contains(n))
                .map(|(_, o, a)| (o, a))
                .collect();
            for name in names {
                let (_, stream, kind) = (TASKS.iter().find(|t| t.name == *name).unwrap().boot)();
                engine.start(stream, kind);
            }
            let mut rig = Rig {
                engine,
                clock,
                changes,
                idle,
                observed: Default::default(),
                first,
            };
            rig.settle();
            rig
        }

        /// Answers every pending effect: an observe idle, any other failed.
        fn settle(&mut self) {
            self.engine.run_until_idle().unwrap();
            loop {
                let pending = self.engine.pending_effects();
                if pending.is_empty() {
                    return;
                }
                for p in pending {
                    let out = match self.idle.iter().find(|(o, _)| *o == p.spec.name) {
                        Some((o, answer)) => {
                            *self.observed.entry(o).or_default() += 1;
                            let custom = self.first.take_if(|(f, _)| f == o);
                            Outcome::Succeeded(custom.map_or_else(|| answer.clone(), |(_, a)| a))
                        }
                        None => Outcome::Failed("scripted".into()),
                    };
                    self.engine.complete(&p.key, out).unwrap();
                }
                self.engine.run_until_idle().unwrap();
            }
        }

        fn advance(&mut self, ms: u64) {
            let target = self.clock.now_ms() + ms;
            while let Some(at) = self.engine.next_timer_at().filter(|t| *t <= target) {
                self.clock.advance_to(at);
                self.settle();
            }
            self.clock.advance_to(target);
            self.settle();
        }
    }

    #[test_id(t7d1h3q)]
    #[test]
    fn an_idle_hour_of_family_a_runs_none_of_its_observes() {
        let names: Vec<&str> = TASKS.iter().map(|t| t.name).collect();
        let mut rig = Rig::new(&names);
        rig.advance(submission_provision::MIN_GAP_MS);
        let silent: Vec<_> = observes()
            .into_iter()
            .filter(|(_, o, _)| !rig.observed.contains_key(o))
            .map(|(n, _, _)| n)
            .collect();
        assert!(silent.is_empty(), "the boot ticks of {silent:?} asked for nothing, so the quiet below proves nothing for them");
        let booted = rig.observed.clone();
        for _ in 0..61 {
            rig.advance(60_000);
        }
        let s = crate::settings::fixture();
        let polls_in_the_hour = |o: &str| {
            TASKS
                .iter()
                .find(|t| t.effects[0] == o)
                .and_then(|t| t.period)
                .map(|p| 61 * 60_000 / (p.every)(&s))
        };
        let ran: Vec<_> = rig
            .observed
            .iter()
            .filter(|(o, n)| {
                *n - booted.get(*o).copied().unwrap_or(0) > polls_in_the_hour(o).unwrap_or(0)
            })
            .collect();
        assert!(ran.is_empty(), "an observe ran in an idle hour: {ran:?}");
    }

    impl Rig {
        fn cause(&mut self, id: &str, stream: &str, kind: EventKind) {
            self.engine.submit(id, stream, kind).unwrap();
            self.settle();
        }

        fn observes_of(&self, observe: &str) -> u64 {
            self.observed.get(observe).copied().unwrap_or(0)
        }
    }

    /// Each cause a row declares, delivered alone after an idle stretch: the row observes once, and
    /// the same cause is no observe for the other rows.
    #[test_id(t5k2m8e)]
    #[test]
    fn every_declared_cause_of_a_family_a_row_wakes_it_once() {
        let s = crate::settings::fixture();
        let names: Vec<&str> = TASKS.iter().map(|t| t.name).collect();
        let mut rig = Rig::new(&names);
        rig.advance(submission_provision::MIN_GAP_MS);
        let mut causes = 0;
        for row in TASKS {
            let observe = observes()
                .into_iter()
                .find(|(n, _, _)| *n == row.name)
                .unwrap()
                .1;
            let gap = (row.cadence_ms)(&s).max(60_000);
            let mut expect_one = |rig: &mut Rig, what: String, cause: &dyn Fn(&mut Rig)| {
                rig.advance(gap);
                let before = rig.observes_of(observe);
                cause(rig);
                rig.advance(gap);
                assert_eq!(
                    rig.observes_of(observe) - before,
                    1,
                    "{}: {what} wakes it once",
                    row.name
                );
                causes += 1;
            };
            for (n, prefix) in row.reads.prefixes().iter().enumerate() {
                let key = format!("{prefix}probe");
                expect_one(&mut rig, format!("a change under {prefix}"), &|rig| {
                    let c = StoreChanged {
                        rev: 10 + n as u64,
                        keys: vec![key.clone()],
                        reload: false,
                        ..Default::default()
                    };
                    rig.changes.set(c.rev);
                    rig.cause(&format!("c/{}/{n}", row.name), STORE_STREAM, c.kind());
                });
            }
            for (n, file) in (row.files)(&s).iter().enumerate() {
                let path = file.to_string_lossy().into_owned();
                expect_one(&mut rig, format!("a change to {path}"), &|rig| {
                    let c = FileChanged {
                        seq: 1000 + n as u64,
                        paths: vec![path.clone()],
                        overflow: false,
                        ..Default::default()
                    };
                    rig.cause(&format!("f/{}/{n}", row.name), FILE_STREAM, c.kind());
                });
            }
            for (n, kind) in row.forge.iter().enumerate() {
                expect_one(
                    &mut rig,
                    format!("a {kind:?} delivery for its repository"),
                    &|rig| {
                        let delivery = runtime::ForgeChanged {
                            repository: "acme/widgets".into(),
                            kind: *kind,
                            number: Some(7),
                        };
                        rig.cause(
                            &runtime::ForgeChanged::submit_id(&format!("{}/{n}", row.name)),
                            runtime::FORGE_STREAM,
                            delivery.kind(),
                        );
                    },
                );
            }
        }
        assert!(
            causes > 20,
            "the rows declared too little for this to prove anything: {causes}"
        );
    }

    /// A row's first observe answers `answer`; the observe it arms a `Due` for runs at `due_ms` from the boot and not a millisecond before.
    fn assert_due(row: &str, answer: String, due_ms: u64) {
        let observe = observes()
            .into_iter()
            .find(|(n, _, _)| *n == row)
            .unwrap()
            .1;
        let mut rig = Rig::first_answer(&[row], Some((observe, answer)));
        assert_eq!(
            rig.observes_of(observe),
            1,
            "{row}: the boot asks for its first observe"
        );
        rig.advance(due_ms - 1);
        assert_eq!(
            rig.observes_of(observe),
            1,
            "{row}: it observes before its due time {due_ms}"
        );
        rig.advance(1);
        assert_eq!(
            rig.observes_of(observe),
            2,
            "{row}: it does not observe at its due time {due_ms}"
        );
    }

    #[test_id(tn3x6dc)]
    #[test]
    fn sweep_target_observes_when_the_first_not_yet_stale_thing_becomes_stale() {
        assert_due(
            sweep_target::NAME,
            serde_json::to_string(&sweep_target::Snapshot {
                next_stale_in_secs: Some(90),
                ..Default::default()
            })
            .unwrap(),
            90_000,
        );
    }

    #[test_id(ty4g7hk)]
    #[test]
    fn sentinel_call_observes_when_a_snooze_a_pause_or_a_marker_ends() {
        assert_due(
            sentinel_call::NAME,
            serde_json::to_string(&sentinel_call::Snapshot {
                next_due_in_ms: Some(90_000),
                ..Default::default()
            })
            .unwrap(),
            90_000,
        );
    }

    #[test_id(trsbo1x)]
    #[test]
    fn sentinel_pass_observes_when_a_land_that_is_not_yet_stale_goes_stale() {
        let snap = sentinel_pass::Snapshot {
            rows: Some(vec![sentinel_pass::Row {
                state: "SUBMITTED".into(),
                ..Default::default()
            }]),
            land_age_secs: Some(40),
            land_stale_secs: 100,
            ..Default::default()
        };
        assert_due(
            sentinel_pass::NAME,
            serde_json::to_string(&snap).unwrap(),
            61_000,
        );
    }

    #[test_id(t8lwoj1)]
    #[test]
    fn sift_observes_when_a_timed_wait_hold_runs_out() {
        let repo = sift::Repo {
            wait_ends_s: Some(90),
            ..Default::default()
        };
        let snap = sift::Snapshot {
            repos: [("spira".to_string(), repo)].into(),
        };
        assert_due(sift::NAME, serde_json::to_string(&snap).unwrap(), 90_000);
    }

    fn pass_due(snap: sentinel_pass::Snapshot, due_ms: u64) {
        assert_due(
            sentinel_pass::NAME,
            serde_json::to_string(&snap).unwrap(),
            due_ms,
        );
    }

    #[test_id(t1r4wi2)]
    #[test]
    fn sentinel_pass_observes_when_a_working_beads_lease_lapses() {
        let row = sentinel_pass::Row {
            state: "WORKING".into(),
            lease_until_ms: Some(100_000),
            ..Default::default()
        };
        pass_due(
            sentinel_pass::Snapshot {
                rows: Some(vec![row]),
                reclaim_grace_secs: 10_800,
                ..Default::default()
            },
            101_000,
        );
    }

    #[test_id(tdkky9b)]
    #[test]
    fn sentinel_pass_observes_when_an_ask_hold_has_stood_the_reclaim_grace() {
        let row = sentinel_pass::Row {
            state: "READY".into(),
            holds: vec!["ask".into()],
            updated_at_ms: Some(50_000),
            ..Default::default()
        };
        pass_due(
            sentinel_pass::Snapshot {
                rows: Some(vec![row]),
                reclaim_grace_secs: 100,
                ..Default::default()
            },
            150_000,
        );
    }

    #[test_id(tgyohpx)]
    #[test]
    fn sentinel_pass_observes_when_a_stack_conflict_marker_comes_to_report_age() {
        let age = spira_config::stack_conflict::REPORT_AGE.as_secs();
        let markers = [("sp-b".to_string(), ("tip".to_string(), age - 100))].into();
        pass_due(
            sentinel_pass::Snapshot {
                conflict_markers: markers,
                ..Default::default()
            },
            100_000,
        );
    }
}

/// Every pool member either batcher refused, mapped to its first unlanded prerequisite.
pub fn batcher_blocks(view: &runtime::event::Projection) -> std::collections::BTreeMap<String, String> {
    let mut blocked: std::collections::BTreeMap<String, String> =
        kit::carry::<batcher_local::Carry>(&batcher_local::SHAPE, view)
            .repos
            .into_values()
            .flat_map(|rc| rc.blocked)
            .collect();
    blocked.extend(
        kit::carry::<batcher_forge::Carry>(&batcher_forge::SHAPE, view)
            .repos
            .into_values()
            .flat_map(|rc| rc.blocked),
    );
    blocked
}
