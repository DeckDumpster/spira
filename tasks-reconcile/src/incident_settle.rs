//! `incident.settle`'s row: its decision is the `incident.settle` decider's, called on the
//! decider contract; here are the runners that read the store, git and the units for it and make
//! the writes it asks for.

use std::collections::BTreeMap;

use decider::{Decider, Values};
pub use deciders::incident_settle::*;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

/// The decider on its own stream.
pub fn registration(pinned: &BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "incident.settle.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring))
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("incident.settle/boot", STREAM, EventKind::new(TICK, ""))
}

/// `Arc<dyn Units>` as the boxed port `RealSettler` reads its detector through.
struct Shared(std::sync::Arc<dyn runtime::units::Units>);

impl runtime::units::Units for Shared {
    fn start(
        &self,
        spec: &runtime::units::UnitSpec,
    ) -> runtime::Result<runtime::units::UnitHandle> {
        self.0.start(spec)
    }
    fn stop(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
        self.0.stop(h)
    }
    fn restart(&self, h: &runtime::units::UnitHandle) -> runtime::Result<()> {
        self.0.restart(h)
    }
    fn facts(&self, h: &runtime::units::UnitHandle) -> runtime::Result<runtime::units::UnitFacts> {
        self.0.facts(h)
    }
}

fn bd(e: &impl crate::Host) -> Result<incident::real::RealBd, String> {
    Ok(incident::real::RealBd {
        lc: Some(crate::lc(e)),
    })
}

/// The observe: `RealSettler`'s reads (the content list, the blocks edges, each fix's state
/// and landing, the detector through the unit port), stopping at an incident's first
/// unlanded fix as `settle_one` does. The label, home repo and release are the row's pinned keys.
pub fn observe(e: &(impl crate::Host + Needs)) -> Result<String, String> {
    use incident::settle::Settler;
    let cfg = spira_config::process::cfg;
    let (label, home_repo, release) = (
        cfg("SPIRA_INCIDENT_LABEL")?,
        cfg("SPIRA_HOME_REPO")?,
        cfg("SPIRA_RELEASE")?,
    );
    let bd = bd(e)?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let settler = incident::settle_real::RealSettler {
        bd: &bd,
        db: String::new(),
        incident_label: label,
        home_repo,
        registry: spira_config::repos::Registry::from_env(BTreeMap::new(), &home),
        release_sha: incident::settle_real::release_sha_of(&release),
        units: e
            .unit_manager()
            .map(|u| Box::new(Shared(u)) as Box<dyn runtime::units::Units>)
            .ok_or_else(|| "no unit manager configured".to_string()),
        fixes: Default::default(),
    };
    let mut incidents = vec![];
    for c in settler.candidates()? {
        let mut inc = observed_incident(&c, settler.clearing(&c));
        let mut all_landed = true;
        for fix in c.fixes.clone() {
            let (mut target, mut by, mut hops) = (fix.clone(), None, 0);
            let state = loop {
                match settler.fix_state(&target) {
                    Ok(incident::settle::FixState::Superseded { by: next }) if hops < 3 => {
                        hops += 1;
                        by = Some(next.clone());
                        target = next;
                    }
                    Ok(incident::settle::FixState::Superseded { .. }) => {
                        break "SUPERSEDED".to_string()
                    }
                    Ok(incident::settle::FixState::Landed) => break "LANDED".to_string(),
                    Ok(incident::settle::FixState::Unlanded(s)) => break s,
                    Err(e) => break format!("unknown: {e}"),
                }
            };
            let landing = if state != "LANDED" {
                Landing::NotInRelease
            } else {
                match settler.landing_in_force(&target) {
                    Ok(Some(l)) => Landing::InForce(l.sha),
                    Ok(None) => settler
                        .landing_on_base(&target)
                        .map_or_else(Landing::Err, |l| Landing::OnBase(l.sha)),
                    Err(e) => settler
                        .landing_on_base(&target)
                        .map_or(Landing::Err(e), |l| Landing::OnBase(l.sha)),
                }
            };
            let stop =
                state != "DROPPED" && !matches!(landing, Landing::InForce(_) | Landing::OnBase(_));
            inc.fixes.push(Fix {
                id: fix,
                state,
                landing,
                by,
            });
            if stop {
                all_landed = false;
                break;
            }
        }
        if all_landed && !inc.fixes.is_empty() {
            inc.detector = match settler.detect(&c) {
                Ok(incident::settle::Detector::Quiet) => Detector::Quiet,
                Ok(incident::settle::Detector::Firing(d)) => Detector::Firing(d),
                Ok(incident::settle::Detector::NoProbe) => Detector::NoProbe,
                Err(e) => Detector::Err(e),
            };
        }
        incidents.push(inc);
    }
    serde_json::to_string(&Snapshot { incidents }).map_err(|e| e.to_string())
}

/// An open incident as the observe hands it over before its fixes are read: its candidate's
/// fields, the reading that cleared it (or why there is none), and the label its fix set carries
/// while its alarm persists.
fn observed_incident(
    c: &incident::settle::Candidate,
    clearing: Result<Option<String>, String>,
) -> Inc {
    let (cleared, clear_err) = match clearing {
        Ok(r) => (r, None),
        Err(e) => (None, Some(e)),
    };
    Inc {
        fired: incident::settle::fired_label(&c.fixes),
        id: c.id.clone(),
        external_ref: c.external_ref.clone().unwrap_or_default(),
        labels: c.labels.clone(),
        fixes: vec![],
        detector: Detector::NoProbe,
        cleared,
        clear_err,
    }
}

/// Every act's runner but the observe, by `spec.name`. Success answers the job back.
pub fn run(e: &impl crate::Host, spec: &runtime::EffectSpec) -> Result<String, String> {
    use incident::ports::Bd;
    let j: Job = serde_json::from_str(&spec.input).map_err(|e| e.to_string())?;
    let done = || serde_json::to_string(&j).map_err(|e| e.to_string());
    match spec.name.as_str() {
        CLOSE => {
            let r = if j.cleared {
                crate::lc(e).call_stdin(
                    &[
                        "close",
                        j.id.as_str(),
                        "--reason-file",
                        "-",
                        "--actor",
                        "incident",
                        "--cleared",
                    ],
                    &j.text,
                )
            } else {
                crate::lc(e).call_stdin(
                    &[
                        "close",
                        j.id.as_str(),
                        "--reason-file",
                        "-",
                        "--actor",
                        "incident",
                    ],
                    &j.text,
                )
            };
            let r = r.map_err(|why| format!("{}: {why}", j.id))?;
            if r.code != 0 {
                return Err(format!("{}: close exited {}: {}", j.id, r.code, r.why()));
            }
            done()
        }
        NOTE => {
            if !bd(e)?.note("", &j.id, &j.text) {
                return Err(format!("{}: bd note failed", j.id));
            }
            done()
        }
        LABEL => {
            if !bd(e)?.label_add("", &j.id, &j.label) {
                return Err(format!("{}: bd label add failed", j.id));
            }
            done()
        }
        LOG => {
            use std::io::Write;
            let path = if j.log.is_empty() {
                e.run_dir().join("incident.log")
            } else {
                std::path::PathBuf::from(&j.log)
            };
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|err| format!("{}: {err}", path.display()))?;
            writeln!(f, "{}", j.text).map_err(|err| err.to_string())?;
            Ok("logged".into())
        }
        other => Err(format!("{NAME}: no runner for {other}")),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "incidents",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "waiting",
        drop: &[],
    },
];

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The unit manager the settle observe reads its detector through.
    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "incidents/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |s| task_kernel::decide::min_gap_ms::<Decide>(NAME, KEYS, s.task_config()),
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| observe(e)),
            (CLOSE, |e, _, s| run(e, s)),
            (NOTE, |e, _, s| run(e, s)),
            (LABEL, |e, _, s| run(e, s)),
            (LOG, |e, _, s| run(e, s)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        None
    }
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("incident.settle.close", runtime::pools::EffectClass::Store),
    ("incident.settle.label", runtime::pools::EffectClass::Store),
    ("incident.settle.log", runtime::pools::EffectClass::Host),
    ("incident.settle.note", runtime::pools::EffectClass::Store),
    (
        "incident.settle.observe",
        runtime::pools::EffectClass::Store,
    ),
];

pub(crate) fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    s.task_config()
        .get("SPIRA_RELEASES")
        .map(std::path::PathBuf::from)
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ts7t4nj)]
    #[test]
    fn the_observe_hands_over_the_label_the_incidents_fix_set_carries_and_why_it_could_not_read_a_clear(
    ) {
        let c = incident::settle::Candidate {
            id: "sp-inc".into(),
            external_ref: Some("incident:u.service".into()),
            labels: vec!["incident".into()],
            fixes: vec!["sp-b".into(), "sp-a".into()],
            filed_at: None,
        };
        let inc = observed_incident(&c, Err("units: bus down".into()));
        assert_eq!(
            inc.fired,
            incident::settle::fired_label(&["sp-a".into(), "sp-b".into()])
        );
        assert!(
            inc.fired.len() > incident::settle::FIRED_LABEL_PREFIX.len(),
            "{}",
            inc.fired
        );
        assert_eq!(
            (inc.id.as_str(), inc.external_ref.as_str(), inc.labels),
            ("sp-inc", "incident:u.service", vec!["incident".to_string()])
        );
        assert_eq!(
            (inc.cleared, inc.clear_err.as_deref()),
            (None, Some("units: bus down"))
        );
        let read = observed_incident(&c, Ok(Some("ended".into())));
        assert_eq!(
            (read.cleared.as_deref(), read.clear_err),
            (Some("ended"), None)
        );
    }
}
