//! `incident.alarms`'s row: its decision is the `incident.alarms` decider's, called on the decider
//! contract, with the store's section snapshot it declares read by the scheduler; here are the
//! runners that read the attempt record, send the pages and the floor's ask, and publish.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::incident_alarms::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream, with the section snapshot it declares read by the scheduler.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "incident.alarms.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("incident.alarms/boot", STREAM, EventKind::new(TICK, ""))
}

/// The runner of [`OBSERVE`]: the attempt record's reading at `now_ms`.
pub fn observe(run_dir: &std::path::Path, now_ms: u64) -> Result<String, String> {
    let all = tsd::alarm::read(run_dir);
    serde_json::to_string(&incident::alarms_pass::attempt_reading(&all, now_ms / 1000))
        .map_err(|e| e.to_string())
}

/// The ports a page delivers through: the store, mail in-process with its
/// mailbox fallback, the wall clock.
pub struct Delivery {
    pub lc: reconciler_engine::lc::Socket,
    pub primary: incident::alarms_pass::MailPrimary,
    pub fallback: incident::alarms_pass::MaildirFallback,
    pub cfg: incident::alarms_pass::Config,
}

impl Delivery {
    /// Delivery through the mail environment `env`, the store behind `lc` and the run directory.
    pub fn of(
        env: mail::env::Env,
        lc: spira_store::lc_call::LcClient,
        run_dir: &std::path::Path,
    ) -> Result<Delivery, String> {
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        let fallback = incident::alarms_pass::MaildirFallback {
            mail_root: env.mail_root.clone(),
            mute: env.mute,
        };
        let cfg = incident::alarms_pass::Config {
            run_dir: run_dir.to_path_buf(),
            host: incident::intake::hostname(),
            fallback: true,
        };
        Ok(Delivery {
            lc: reconciler_engine::lc::Socket(lc),
            primary: incident::alarms_pass::MailPrimary { env, bd },
            fallback,
            cfg,
        })
    }

    fn with<R>(&self, f: impl FnOnce(&incident::alarms_pass::Ports) -> R) -> R {
        let ports = incident::alarms_pass::Ports {
            lc: &self.lc,
            primary: &self.primary,
            fallback: &self.fallback,
            clock: &runtime::ports::WallClock,
        };
        f(&ports)
    }
}

/// The runner of [`PAGE`] and [`FLOOR_ASK`]: `deliver` (primary, then the fallback), which
/// records each attempt itself. A page answers the ask; a floor ask answers `<binding>\t<ask>`.
pub fn send(d: &Delivery, input: &str) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let ask = d.with(|p| {
        incident::alarms_pass::deliver(
            p,
            &d.cfg,
            incident::alarms_pass::CALLER,
            &s.kind,
            &s.reference,
            &s.message,
            d.cfg.fallback,
        )
    })?;
    match s.binding {
        Some(b) => Ok(format!("{b}\t{ask}")),
        None => Ok(ask),
    }
}

/// The runner of [`PUBLISH`]: `section publish-status --expect-rev`.
pub fn publish(lc: &spira_store::lc_call::LcClient, input: &str) -> Result<String, String> {
    let p: Publish = serde_json::from_str(input).map_err(|e| e.to_string())?;
    incident::alarms_pass::publish_section(
        &reconciler_engine::lc::Socket(lc.clone()),
        &p.body,
        &p.rev,
    )
    .map(|()| "published".into())
}

/// The runner of [`ATTEMPT`]: one attempt row, as `incident alarm` writes it. The page
/// runners record their own; this is for an attempt made outside them.
pub fn attempt(run_dir: &std::path::Path, input: &str) -> Result<String, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let s = |k: &str| v[k].as_str().unwrap_or_default().to_string();
    let outcome = if v["delivered"].as_bool() == Some(true) {
        tsd::alarm::Outcome::Delivered { id: s("id") }
    } else {
        tsd::alarm::Outcome::Failed {
            reason: s("reason"),
        }
    };
    let a = tsd::alarm::Attempt {
        at: v["at"].as_u64().unwrap_or(0),
        caller: s("caller"),
        kind: s("kind"),
        reference: s("reference"),
        outcome,
        message: None,
    };
    a.write(run_dir, &incident::intake::hostname())
        .map(|_| "recorded".into())
        .map_err(|e| e.to_string())
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("pages"),
    runtime::rows::Part::Map {
        name: "floors",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "floor_asks",
        drop: &[],
    },
    runtime::rows::Part::Field("status"),
];

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Only(&["telemetry/sections/"]),
        plane: runtime::Plane::Work,
        signal: &[PAGE, FLOOR_ASK],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| observe(e.run_dir(), now_ms())),
            (ATTEMPT, |e, _, s| attempt(e.run_dir(), &s.input)),
            (PUBLISH, |e, _, s| publish(&crate::lc(e), &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.alarms.attempt", runtime::pools::EffectClass::Host),
    (
        "incident.alarms.floor_ask",
        runtime::pools::EffectClass::Store,
    ),
    (
        "incident.alarms.observe",
        runtime::pools::EffectClass::Store,
    ),
    ("incident.alarms.page", runtime::pools::EffectClass::Store),
    (
        "incident.alarms.publish",
        runtime::pools::EffectClass::Store,
    ),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    vec![tsd::family_path(s.run_dir(), "alarm-attempt")]
}

/// Wall time in ms, for a runner whose reading is an age (the effect itself runs on the host).
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use decider::{Ask, Facts};
    use runtime::taskrig::TaskRig;

    use super::*;

    fn pinned() -> BTreeMap<String, String> {
        [
            (CADENCE_KEY, "45"),
            ("SPIRA_RUN", "run-pin"),
            ("SPIRA_MAIL", "mail-pin"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
    }

    /// The store's section snapshot: the Alarms section as last published, if it was.
    struct Sections(Arc<Mutex<Option<serde_json::Value>>>);

    impl runtime::facts::FactSource for Sections {
        fn fetch(&self, task: &str, asks: &[Ask]) -> Result<Facts, String> {
            assert_eq!((task, asks), (NAME, Decide::default().declares()));
            let sections: Vec<serde_json::Value> = self
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|s| serde_json::json!({ "section": s, "freshness": {"state": "Fresh"} }))
                .collect();
            Ok(Facts {
                reads: [(
                    SECTIONS.to_string(),
                    serde_json::json!({ "sections": sections }).to_string(),
                )]
                .into(),
                ..Facts::default()
            })
        }
    }

    /// The row over a store whose Alarms section is what its publish wrote.
    fn rig(reg: Registration) -> TaskRig {
        let store = Arc::new(Mutex::new(None));
        let held = store.clone();
        TaskRig::new(1, reg)
            .expect("the row boots")
            .with_facts(Arc::new(Sections(store)))
            .double(OBSERVE, |_| {
                serde_json::to_string(&incident::alarms_pass::AttemptReading::default())
                    .map_err(|e| e.to_string())
            })
            .double(PUBLISH, move |input| {
                let p: Publish = serde_json::from_str(input).map_err(|e| e.to_string())?;
                let mut body = p.body;
                body["metadata"]["resourceVersion"] = serde_json::json!("1");
                *held.lock().unwrap() = Some(body);
                Ok("published".into())
            })
    }

    /// Whether each publish the engine ran was journaled.
    fn publishes(rig: &TaskRig) -> Vec<bool> {
        rig.requested()
            .iter()
            .filter(|r| r.name == PUBLISH)
            .map(|r| r.journaled)
            .collect()
    }

    /// Every effect row the journal holds: the observe is a probe, so these are the publish's.
    fn journaled_effects(rig: &TaskRig) -> Vec<String> {
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag.starts_with("effect."))
            .map(|e| e.kind.tag.to_string())
            .collect()
    }

    /// Boots the row, then lets its clock reach the deadline its first pass armed: the second
    /// after the Alarms section reaches its target latency.
    fn first_pass_and_the_standing_one(rig: &mut TaskRig) {
        let (_, stream, tick) = boot();
        rig.tick(stream, tick).expect("the first pass runs");
        rig.advance((incident::alarms_pass::TARGET_LATENCY_S + 1) * 1000)
            .expect("the standing pass runs");
    }

    #[test_id(tz6xpn6)]
    #[test]
    fn under_act_a_changed_status_is_journaled_and_the_standing_republish_runs_unjournaled() {
        let mut rig = rig(registration(&pinned()));
        first_pass_and_the_standing_one(&mut rig);
        assert_eq!(publishes(&rig), [true, false]);
        assert_eq!(
            journaled_effects(&rig),
            [EFFECT_REQUESTED, EFFECT_SUCCEEDED],
            "only the changed status is journaled"
        );
        let standing = &rig
            .requested()
            .iter()
            .filter(|r| r.name == PUBLISH)
            .collect::<Vec<_>>()[1];
        let p: Publish = serde_json::from_str(&standing.input).unwrap();
        assert_eq!(
            (standing.key.as_str(), p.rev.as_str()),
            ("incident.alarms:publish:1", "1")
        );
    }

    #[test_id(tbpoy8z)]
    #[test]
    fn under_observe_the_changed_status_is_shadowed_and_the_standing_republish_is_dropped() {
        let mut rig = rig(registration(&pinned()).with_mode(Mode::Observe));
        first_pass_and_the_standing_one(&mut rig);
        let observes = rig.requested().iter().filter(|r| r.name == OBSERVE).count();
        assert_eq!(observes, 2, "both passes ran");
        assert_eq!(publishes(&rig), Vec::<bool>::new());
        assert_eq!(journaled_effects(&rig), [EFFECT_SHADOWED]);
    }

    #[test_id(t9pkq2k)]
    #[test]
    fn under_a_halt_of_the_work_plane_the_changed_status_is_held_and_the_standing_republish_is_dropped(
    ) {
        let mut rig = rig(registration(&pinned()));
        rig.deliver(HALT_STREAM, EventKind::new(SCHEDULER_HALTED, "test"))
            .unwrap();
        first_pass_and_the_standing_one(&mut rig);
        let observes = rig.requested().iter().filter(|r| r.name == OBSERVE).count();
        assert_eq!(observes, 2, "both passes ran");
        assert_eq!(publishes(&rig), Vec::<bool>::new());
        assert_eq!(journaled_effects(&rig), [EFFECT_HELD]);
    }
}
