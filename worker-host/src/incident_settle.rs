//! `incident.settle.observe` and `incident.settle.log`: what the active release, git and the
//! units say of the incidents the scheduler handed over, and the log line a settle appends.

use std::collections::BTreeMap;
use std::io::Write;

use deciders::incident_settle::{Detector, Job, Landing, Look, LookInc, Reading, Readings};
use incident::settle::Settler;

use crate::env::Env;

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

/// The landing of `target`, the detector and the clearing reading of every incident in `input`
/// (a [`Look`]), stopping at an incident's first fix that has not landed as `settle_one` does.
pub fn observe(env: &Env, input: &str) -> Result<String, String> {
    let look: Look = serde_json::from_str(input).map_err(|e| format!("the look: {e}"))?;
    let cfg = spira_config::process::cfg;
    let (home_repo, release) = (cfg("SPIRA_HOME_REPO")?, cfg("SPIRA_RELEASE")?);
    let home = spira_config::resolve::locate_home_for_process()?;
    let bd = incident::real::RealBd {
        lc: Some(spira_store::lc_call::LcClient::socket(
            env.lc_socket.clone(),
        )),
    };
    let settler = incident::settle_real::RealSettler {
        bd: &bd,
        db: String::new(),
        incident_label: String::new(),
        home_repo,
        registry: spira_config::repos::Registry::from_env(BTreeMap::new(), &home),
        release_sha: incident::settle_real::release_sha_of(&release),
        units: env
            .units
            .clone()
            .map(|u| Box::new(Shared(u)) as Box<dyn runtime::units::Units>)
            .ok_or_else(|| "no unit manager configured".to_string()),
        fixes: Default::default(),
    };
    let incidents = look
        .incidents
        .iter()
        .map(|inc| reading(&settler, inc))
        .collect();
    serde_json::to_string(&Readings { incidents }).map_err(|e| e.to_string())
}

fn reading(settler: &incident::settle_real::RealSettler<'_>, inc: &LookInc) -> Reading {
    let candidate = incident::settle::Candidate {
        id: inc.id.clone(),
        external_ref: Some(inc.external_ref.clone()).filter(|r| !r.is_empty()),
        labels: inc.labels.clone(),
        fixes: inc.fixes.iter().map(|f| f.id.clone()).collect(),
        filed_at: incident::run::parse_iso8601(&inc.created_at).map(|t| t as u64),
    };
    let (cleared, clear_err) = match settler.clearing(&candidate) {
        Ok(r) => (r, None),
        Err(e) => (None, Some(e)),
    };
    let mut landings = vec![];
    let mut all_landed = true;
    for fix in &inc.fixes {
        let landing = if fix.state != "LANDED" {
            Landing::NotInRelease
        } else {
            match settler.landing_in_force(&fix.target) {
                Ok(Some(l)) => Landing::InForce(l.sha),
                Ok(None) => settler
                    .landing_on_base(&fix.target)
                    .map_or_else(Landing::Err, |l| Landing::OnBase(l.sha)),
                Err(e) => settler
                    .landing_on_base(&fix.target)
                    .map_or(Landing::Err(e), |l| Landing::OnBase(l.sha)),
            }
        };
        let stop =
            fix.state != "DROPPED" && !matches!(landing, Landing::InForce(_) | Landing::OnBase(_));
        landings.push(landing);
        if stop {
            all_landed = false;
            break;
        }
    }
    let detector = if all_landed && !inc.fixes.is_empty() {
        match settler.detect(&candidate) {
            Ok(incident::settle::Detector::Quiet) => Detector::Quiet,
            Ok(incident::settle::Detector::Firing(d)) => Detector::Firing(d),
            Ok(incident::settle::Detector::NoProbe) => Detector::NoProbe,
            Err(e) => Detector::Err(e),
        }
    } else {
        Detector::NoProbe
    };
    Reading {
        id: inc.id.clone(),
        landings,
        detector,
        cleared,
        clear_err,
        fired: incident::settle::fired_label(&candidate.fixes),
    }
}

/// Appends the line to the incident log, or to `incident.log` under the run directory when the
/// configured path is blank.
pub fn log(env: &Env, input: &str) -> Result<String, String> {
    let job: Job = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let path = if job.log.is_empty() {
        env.run_dir.join("incident.log")
    } else {
        std::path::PathBuf::from(&job.log)
    };
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| format!("{}: {err}", path.display()))?;
    writeln!(f, "{}", job.text).map_err(|err| err.to_string())?;
    Ok("logged".into())
}
