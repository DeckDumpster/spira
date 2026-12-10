//! `watch.throughput`'s row: its decision is the `watch-throughput` decider's, called on the
//! decider contract with the batchers' carries as declared facts; here are the runners that read
//! the landings for it and file, close and clear what it asks.
//!
//! The store reads its decision rests on are the decider's declared facts: the live rows, the idle
//! prerequisites' rows and the day's rounds. The observe reads what lies outside them: the landing
//! refs, the round record files (`show-batch`, `open_batches`) and, for the beads the decider names,
//! their hold releases (`history`).

use std::collections::BTreeMap;

use runtime::event::*;
use task_kernel::decide::Wiring;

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

/// The decider on its own stream, with the batchers' carries handed to it; a config value it
/// refuses stops this row alone.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    crate::decided::registration::<Decide>(NAME, wiring, pinned)
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("watch.throughput/boot", STREAM, EventKind::new(TICK, ""))
}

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

/// The store prefixes whose change wakes the row, and the ones its declared reads and its observe look at.
pub const READS: task_kernel::Reads = task_kernel::Reads::Looks {
    wakes: &["lifecycle/", "batches/", "deliveries/", "planning/"],
    looks: &["locks/lifecycle/", "readiness/", "incidents/", "history/"],
};

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: READS,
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
            (FILE, |_, _, s| file(&s.input)),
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
    use decider::Decider;
    use runtime::taskrig::TaskRig;

    fn pinned(stall: &str) -> BTreeMap<String, String> {
        KEYS.iter()
            .map(|k| (k.to_string(), "60".to_string()))
            .chain([("SPIRA_THROUGHPUT_STALL_SECS".to_string(), stall.to_string())])
            .collect()
    }

    /// The store's rows for a stalled `b1` behind the live `dep`.
    struct Rows;

    impl runtime::facts::FactSource for Rows {
        fn fetch(&self, _: &str, asks: &[decider::Ask]) -> Result<decider::Facts, String> {
            let rows = |fact: &str| match fact {
                LIVE_ROWS => serde_json::json!([
                    {"bead_id": "b1", "state": "SUBMITTED", "repo": "r", "since": "8000", "holds": "[]", "blocked_by": []},
                    {"bead_id": "dep", "state": "SUBMITTED", "repo": "q", "since": "9000", "holds": "[]", "blocked_by": []},
                ]),
                _ => serde_json::json!([]),
            };
            let reads = asks.iter().filter_map(|a| match a {
                decider::Ask::Read { fact, .. } => Some((fact.clone(), rows(fact).to_string())),
                _ => None,
            });
            Ok(decider::Facts {
                reads: reads.collect(),
                ..Default::default()
            })
        }
    }

    #[derive(Default)]
    struct ForgeBlocking;

    impl Decider for ForgeBlocking {
        type State = deciders::batcher_forge::Carry;
        type Config = ();

        fn configure(_: &decider::Values) -> Result<(), String> {
            Ok(())
        }

        fn declares(&self) -> &[decider::Ask] {
            &[]
        }

        fn decide(
            &self,
            _: &decider::Input<'_, Self::State, ()>,
        ) -> decider::Decision<Self::State> {
            let repo = deciders::batcher_forge::RepoCarry {
                blocked: BTreeMap::from([("b1".to_string(), "dep".to_string())]),
                ..Default::default()
            };
            decider::Decision {
                effects: vec![],
                carry: deciders::batcher_forge::Carry {
                    repos: BTreeMap::from([("r".to_string(), repo)]),
                },
                next_wake_ms: None,
            }
        }
    }

    fn forge_blocking() -> Registration {
        let wiring = Wiring {
            stream: deciders::batcher_forge::STREAM,
            wake: deciders::batcher_forge::TICK,
            state: deciders::batcher_forge::STATE,
            heard: "batcher.forge.heard",
            source: None,
        };
        crate::decided::registration::<ForgeBlocking>(
            deciders::batcher_forge::NAME,
            wiring,
            &BTreeMap::new(),
        )
    }

    /// The throughput row's requests after one turn on a landing stalled past its bound, its
    /// member `b1` behind the live prerequisite `dep`, with `among` registered beside it.
    fn stalled_among(among: Vec<Registration>) -> (Vec<String>, TaskRig) {
        let snap = Snapshot {
            readable: true,
            released: BTreeMap::from([("b1".to_string(), None)]),
            landings: vec![RepoLanding {
                repo: "r".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let body = serde_json::to_string(&snap).unwrap();
        let forge = !among.is_empty();
        let mut regs = vec![registration(&pinned("600"))];
        regs.extend(among);
        let mut rig = TaskRig::among(1, regs)
            .unwrap()
            .with_facts(std::sync::Arc::new(Rows))
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(FILE, |_| Ok("filed".into()));
        rig.advance(10_000_000).unwrap();
        if forge {
            rig.tick(
                deciders::batcher_forge::STREAM,
                EventKind::new(deciders::batcher_forge::TICK, ""),
            )
            .unwrap();
        }
        let (_, stream, tick) = boot();
        rig.tick(stream, tick).unwrap();
        let asked = rig.requested().iter().map(|q| q.name.clone()).collect();
        (asked, rig)
    }

    #[test_id(tqh2uz0)]
    #[test]
    fn a_member_the_forge_batcher_carries_as_blocked_waits_on_its_prerequisite_instead_of_filing() {
        let (alone, _) = stalled_among(vec![]);
        assert!(alone.iter().any(|n| n == FILE), "{alone:?}");
        let (beside, rig) = stalled_among(vec![forge_blocking()]);
        assert!(!beside.iter().any(|n| n == FILE), "{beside:?}");
        let state = rig
            .journaled()
            .iter()
            .rev()
            .find(|e| e.kind.tag == STATE && e.kind.body.contains("waiting_on"))
            .map(|e| e.kind.body.clone())
            .unwrap_or_default();
        assert!(state.contains("b1 waiting on dep (SUBMITTED)"), "{state}");
    }

    #[test_id(t3zuuuj)]
    #[test]
    fn the_decider_parks_a_provisional_member_by_the_reason_the_lifecycle_gives_it() {
        assert_eq!(
            deciders::watch_throughput::rows::PARKED_PROVISIONAL,
            lifecycle::bead::DELIVERED_CERTIFIES_NOTHING
        );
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
}
