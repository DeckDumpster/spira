//! `watch.throughput`'s row: its decision is the `watch-throughput` decider's, called on the
//! decider contract with the batchers' carries as declared facts; here are the runners that read
//! the landings for it and file, close and clear what it asks.
//!
//! The observe keeps its store reads, each chained on an earlier answer: the live rows (`list
//! --state`), the idle prerequisites' rows (`list --ids`, ids from the live rows), the day's
//! rounds (`list --batches --window`), a stalled bead's hold releases (`history`, per bead that
//! would stall its repo), and the round records' batches (`show-batch`, `open_batches`).

use std::collections::BTreeMap;

use decider::Decider;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

pub use deciders::watch_throughput::*;

/// What an observe's store calls share: the deadline less a margin for the rest of the observe.
pub const STORE_BOUND: std::time::Duration = std::time::Duration::from_millis(DEADLINE_MS - 10_000);

/// What the observe reads besides the stores: the halt and maintenance markers, the release records, the queue's round record files, and the landing refs.
pub fn files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let run = s.run_dir();
    let queue = s.queue_dir();
    let repos = std::fs::read_dir(queue)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir());
    let mut out = vec![
        run.join("release/machine"),
        spira_world::freeze::maintenance_path(run),
        queue.to_path_buf(),
    ];
    out.extend(repos);
    out.extend(task_kernel::dirs::repo_map_files(s));
    out.sort();
    out.dedup();
    out
}

/// A row whose config was refused: it decides nothing, and the scheduler's status names why.
struct Refused;

impl Handler for Refused {
    fn interests(&self) -> &[EventKindTag] {
        &[]
    }

    fn handle(&self, _: &Ctx, _: &Projection, _: &Event) -> Vec<Command> {
        vec![]
    }
}

/// The decider on its own stream, with the batchers' carries handed to it; a config value it
/// refuses stops this row alone.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = decider::Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let rows = runtime::row_codec!(STREAM, STATE, ROW_PARTS);
    let config = match Decide::configure(&values) {
        Ok(config) => config,
        Err(why) => {
            return Registration::new(NAME, Refused)
                .with_refused(Some(why))
                .with_rows(rows)
        }
    };
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(rows)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.throughput/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("blind"),
    runtime::rows::Part::Field("blind_since_ms"),
    runtime::rows::Part::Field("restarting"),
    runtime::rows::Part::Map {
        name: "stalled",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "closing",
        drop: &[],
    },
    runtime::rows::Part::Field("halted"),
    runtime::rows::Part::Field("resumed_at"),
    runtime::rows::Part::Map {
        name: "waiting_on",
        drop: &[],
    },
    runtime::rows::Part::Field("conditions"),
    runtime::rows::Part::Map {
        name: "published",
        drop: &[],
    },
];

/// Closes the incident of an ended episode, cause `cleared`.
pub fn close(input: &str) -> Result<String, String> {
    let c: Closing = serde_json::from_str(input).map_err(|e| format!("{CLOSE}: {e}"))?;
    let bd = incident::real::RealBd::from_env()?;
    incident::clear::close_cleared(&incident::clear::Real(bd), &c.reference, &c.evidence)
}

/// The incident for one stall episode, filed express at P0 against the home repo, keyed so a
/// refiling of the same episode bumps the existing bead rather than opening another.
pub fn file(input: &str) -> Result<String, String> {
    let f: Filing = serde_json::from_str(input).map_err(|e| format!("{FILE}: {e}"))?;
    let reference = f.reference();
    incident::intake::file_payload_with(&f.title, f.body.as_bytes(), |env| tune(env, reference))
        .map(|()| format!("filed {}", f.title))
}

fn tune(env: &mut incident::intake::Env, reference: String) {
    env.priority = "0".into();
    env.express = true;
    env.fenrir_exempt = true;
    env.repo = Some(env.home_repo.clone());
    env.reference = Some(reference);
    env.clear = incident::clear::by(incident::clear::LANDING_STALL);
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    fn throughput_snapshot(&self, input: &str) -> Result<String, String>;
    fn clear_round_records(&self, input: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &["lifecycle/", "batches/", "deliveries/", "planning/"],
            looks: &["locks/lifecycle/", "readiness/", "incidents/", "history/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[
            task_kernel::topics::LAND_REF_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, s| {
                e.watch_track(&s.input);
                e.throughput_snapshot(&s.input)
            }),
            (FILE, |_, _, s| file(&s.input)),
            (CLEAR, |e, _, s| e.clear_round_records(&s.input)),
            (CLOSE, |_, _, s| close(&s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "watch.throughput.observe",
        runtime::pools::EffectClass::Host,
    ),
    ("watch.throughput.file", runtime::pools::EffectClass::Store),
    ("watch.throughput.clear", runtime::pools::EffectClass::Host),
    ("watch.throughput.close", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn pinned(stall: &str) -> BTreeMap<String, String> {
        KEYS.iter()
            .map(|k| (k.to_string(), "60".to_string()))
            .chain([("SPIRA_THROUGHPUT_STALL_SECS".to_string(), stall.to_string())])
            .collect()
    }

    #[test_id(t3qyyss)]
    #[test]
    fn a_refused_bound_stops_this_row_alone_naming_the_key_and_a_good_one_asks_the_observe() {
        let (_, stream, tick) = boot();
        let mut refused = TaskRig::new(1, registration(&pinned("soon"))).unwrap();
        refused.tick(stream, tick.clone()).unwrap();
        assert!(refused.requested().is_empty());
        let why = refused.engine().status().tasks[0].refused.clone().unwrap();
        assert!(why.contains("SPIRA_THROUGHPUT_STALL_SECS"), "{why}");
        let mut built = TaskRig::new(1, registration(&pinned("600"))).unwrap();
        built.tick(stream, tick).unwrap();
        let asked: Vec<_> = built.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }

    #[test_id(t4sfyp0)]
    #[test]
    fn the_deciders_copies_of_the_kits_wording_are_the_kits_own() {
        let a = task_kernel::activation::Activation {
            sha: "0123456789abcdef".into(),
            since: 1_709_164_800,
        };
        let ours = Activation {
            sha: a.sha.clone(),
            since: a.since,
        };
        assert_eq!(
            restart_overrun(&ours, 120, "down"),
            task_kernel::activation::restart_overrun(&a, 120, "down")
        );
        let m = spira_world::freeze::Maintenance {
            owner: "world".into(),
            why: "compact".into(),
            since: 1_709_164_800,
            pid: 7,
        };
        assert_eq!(
            maintenance_orphaned(&crate::world::maintenance_of(&m, false)),
            task_kernel::activation::maintenance_orphaned(&m)
        );
        let h = crate::halt::Halt {
            since: 1_709_164_800,
            why: "x".into(),
        };
        assert_eq!(
            crate::world::halt_of(&h).held_text(1_709_164_900),
            h.held_text(1_709_164_900)
        );
    }
}
