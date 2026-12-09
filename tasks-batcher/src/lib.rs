//! The batcher task group: `batcher.local` and `batcher.forge`. A host lists the rows through
//! [`Batchers::TASKS`], naming its own settings and effects.

use std::marker::PhantomData;
use std::path::PathBuf;

use task_kernel::dirs::{repo_dirs, repo_map_files};
use task_kernel::topics::{ALL_REF_TOPICS, LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS};
use task_kernel::{Reads, Task};

pub mod batcher_forge;
pub mod batcher_local;

/// Why a re-pin of `key` waits: the batcher is driving a round on a key it pins.
pub fn repin_hold(engine: &runtime::Engine, key: &str) -> Option<&'static str> {
    let driving = engine
        .carry_body(batcher_local::NAME, batcher_local::STATE)
        .is_some_and(|b| batcher_local::driving(&b));
    (driving && batcher_local::KEYS.contains(&key))
        .then_some("the batcher to finish the round it is driving")
}

/// What the batchers ask of the host's effects.
pub trait Host: 'static {
    fn refs(&self) -> &spira_pub::refs::RefBus;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    /// Files an operator ask through the host's alarm delivery; `input` is an [`batcher_local::Ask`].
    fn send_ask(&self, input: &str) -> Result<String, String>;
    /// Raises an `incident alarm` from a serialised finding.
    fn raise_alarm(&self, input: &str) -> Result<String, String>;
    /// Ends the alarm condition `reference`.
    fn clear_alarm(&self, reference: &str) -> Result<String, String>;
}

fn run_files(s: &impl task_kernel::Settings) -> Vec<PathBuf> {
    let run = s.run_dir();
    vec![
        run.to_path_buf(),
        run.join(spira_config::stack_conflict::DIR),
    ]
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("batcher.forge.arm", Forge),
        ("batcher.forge.assemble", Git),
        ("batcher.forge.batch_open", Forge),
        ("batcher.forge.fetch", Git),
        ("batcher.forge.file", Store),
        ("batcher.forge.note_left_out", Store),
        ("batcher.forge.observe", Store),
        ("batcher.forge.shots", Container),
        ("batcher.forge.verdict_write", Store),
        ("batcher.forge.withdraw", Store),
        ("batcher.local.abandon", Store),
        ("batcher.local.assemble", Git),
        ("batcher.local.certify", Unit),
        ("batcher.local.corpus", Unit),
        ("batcher.local.eject", Store),
        ("batcher.local.eject_red", Store),
        ("batcher.local.fetch", Git),
        ("batcher.local.file", Store),
        ("batcher.local.image_build", Unit),
        ("batcher.local.image_clean", Git),
        ("batcher.local.image_rework", Store),
        ("batcher.local.land", Host),
        ("batcher.local.lc_certify", Store),
        ("batcher.local.note_left_out", Store),
        ("batcher.local.observe", Store),
        ("batcher.local.pause", Store),
        ("batcher.local.pause_ask", Store),
        ("batcher.local.pause_alarm", Store),
        ("batcher.local.pause_clear", Store),
        ("batcher.local.promote", Git),
        ("batcher.local.rebase_stale", Unit),
        ("batcher.local.keep_certify_output", Host),
        ("batcher.local.stop_scopes", Unit),
        ("batcher.local.redrive", Unit),
        ("batcher.local.round_open", Store),
        ("batcher.local.stage_test", Git),
        ("batcher.local.supersede_reds", Store),
        ("batcher.local.clear_landed", Store),
        ("batcher.local.stage", Unit),
        ("batcher.local.withdraw", Store),
    ]
};

/// The batchers' rows for a host whose settings are `S` and whose effects are `E`.
pub struct Batchers<S, E>(PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: Host> Batchers<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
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
                    repo_map_files(s),
                    run_files(s),
                    repo_dirs(|r| s.run_dir().join("rounds-pace").join(r)),
                    repo_dirs(|r| s.queue_dir().join(r)),
                    vec![s.run_dir().join("rounds"), s.run_dir().join("worktree")],
                ]
                .concat()
            },
            units: |_| vec![],
            forge: &[],
            topics: &[
                spira_pub::topics::GATE_JOBS,
                LAND_REF_TOPICS,
                SPIRA_BRANCH_TOPICS,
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
            wake: task_kernel::wake::keep,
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
            files: repo_map_files,
            units: |_| vec![],
            forge: &[runtime::ForgeKind::PullRequest],
            topics: &[ALL_REF_TOPICS],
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
            wake: task_kernel::wake::keep,
            build: |s| batcher_forge::BatcherForge::from_settings(s).registration(),
        },
    ];
}

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use std::path::Path;

    struct Fake(BTreeMap<String, String>);

    impl task_kernel::Settings for Fake {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue")
        }
        fn repo_map(&self) -> &Path {
            Path::new("repos.json")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    struct NoHost;

    impl Host for NoHost {
        fn refs(&self) -> &spira_pub::refs::RefBus {
            unreachable!()
        }
        fn units(&self) -> Option<&dyn runtime::units::Units> {
            None
        }
        fn send_ask(&self, _: &str) -> Result<String, String> {
            unreachable!()
        }
        fn raise_alarm(&self, _: &str) -> Result<String, String> {
            unreachable!()
        }
        fn clear_alarm(&self, _: &str) -> Result<String, String> {
            unreachable!()
        }
    }

    #[test_id(t6i4ame)]
    #[test]
    fn each_row_runs_every_effect_it_declares_except_the_unit_ones_the_host_serves() {
        for t in Batchers::<Fake, NoHost>::TASKS {
            let run: Vec<&str> = t.runners.iter().map(|(n, _)| *n).collect();
            let unrun: Vec<&&str> = t
                .effects
                .iter()
                .filter(|e| !run.contains(e) && !e.starts_with("unit."))
                .collect();
            assert!(unrun.is_empty(), "{}: no runner for {unrun:?}", t.name);
        }
    }

    #[test_id(tf8csch)]
    #[test]
    fn the_rows_pin_each_key_they_declare_and_a_missing_key_refuses_the_build() {
        let all: BTreeMap<String, String> = Batchers::<Fake, NoHost>::TASKS
            .iter()
            .flat_map(|t| t.keys.iter().flat_map(|k| k.iter()))
            .map(|k| (k.to_string(), "1".to_string()))
            .collect();
        for t in Batchers::<Fake, NoHost>::TASKS {
            assert!((t.build)(&Fake(all.clone())).name == t.name);
        }
        let refused = std::panic::catch_unwind(|| {
            (Batchers::<Fake, NoHost>::TASKS[0].build)(&Fake(BTreeMap::new()))
        });
        assert!(refused.is_err());
    }

    #[test_id(tk4i5cv)]
    #[test]
    fn the_hand_offs_a_batcher_hears_wake_both_batcher_streams() {
        for tag in batcher_local::WAKES {
            let to = task_kernel::shape::targets(tag);
            assert!(to.contains(&batcher_local::STREAM) && to.contains(&batcher_forge::STREAM));
        }
    }
}
