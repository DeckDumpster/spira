//! `incident.settle.observe` and `incident.settle.log`: what the active release, git and the
//! units say of the incidents the scheduler handed over, and the log line a settle appends.

use std::collections::BTreeMap;
use std::io::Write;

use deciders::incident_settle::{
    Detector, Job, Landing, Look, LookFix, LookInc, Reading, Readings,
};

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

/// What the release, git and the units say of the incidents the scheduler read.
pub struct Reads {
    pub registry: spira_config::repos::Registry,
    pub home_repo: String,
    pub release_sha: Option<String>,
    pub units: Result<Box<dyn runtime::units::Units>, String>,
}

/// The landing of each fix of every incident in `input` (a [`Look`]), stopping at an incident's
/// first fix that has not landed as `settle_one` does, the detector and the clearing reading.
pub fn observe(env: &Env, input: &str) -> Result<String, String> {
    let look: Look = serde_json::from_str(input).map_err(|e| format!("the look: {e}"))?;
    let cfg = spira_config::process::cfg;
    let (home_repo, release) = (cfg("SPIRA_HOME_REPO")?, cfg("SPIRA_RELEASE")?);
    let home = spira_config::resolve::locate_home_for_process()?;
    let reads = Reads {
        registry: spira_config::repos::Registry::from_env(BTreeMap::new(), &home),
        home_repo,
        release_sha: incident::settle_real::release_sha_of(&release),
        units: env
            .units
            .clone()
            .map(|u| Box::new(Shared(u)) as Box<dyn runtime::units::Units>)
            .ok_or_else(|| "no unit manager configured".to_string()),
    };
    let incidents = look
        .incidents
        .iter()
        .map(|inc| reads.reading(inc))
        .collect();
    serde_json::to_string(&Readings { incidents }).map_err(|e| e.to_string())
}

impl Reads {
    /// Where `fix` landed: in the active release, on the landing ref only, or nowhere.
    fn landing(&self, fix: &LookFix) -> Landing {
        use incident::settle_real::{in_force, landing_on, place};
        if fix.state != "LANDED" {
            return Landing::NotInRelease;
        }
        let Some(repo) = fix.repo.as_deref() else {
            return Landing::Err(format!("{} not found", fix.target));
        };
        let repo = if repo.is_empty() {
            &self.home_repo
        } else {
            repo
        };
        let on_base = || {
            place(&self.registry, repo)
                .and_then(|(root, base)| landing_on(&root, &base, &fix.target))
        };
        match in_force(
            &self.registry,
            &self.home_repo,
            self.release_sha.as_deref(),
            repo,
            &fix.target,
        ) {
            Ok(Some(l)) => Landing::InForce(l.sha),
            Ok(None) => on_base().map_or_else(Landing::Err, |l| Landing::OnBase(l.sha)),
            Err(e) => on_base().map_or(Landing::Err(e), |l| Landing::OnBase(l.sha)),
        }
    }

    pub fn reading(&self, inc: &LookInc) -> Reading {
        use incident::settle_real::{clearing_in, detect_in};
        let external_ref = Some(inc.external_ref.as_str()).filter(|r| !r.is_empty());
        let filed_at = incident::run::parse_iso8601(&inc.created_at).map(|t| t as u64);
        let (cleared, clear_err) =
            match clearing_in(&self.units, &inc.labels, external_ref, filed_at) {
                Ok(r) => (r, None),
                Err(e) => (None, Some(e)),
            };
        let mut landings = vec![];
        let mut all_landed = true;
        for fix in &inc.fixes {
            let landing = self.landing(fix);
            let stop = fix.state != "DROPPED"
                && !matches!(landing, Landing::InForce(_) | Landing::OnBase(_));
            landings.push(landing);
            if stop {
                all_landed = false;
                break;
            }
        }
        let detector = if all_landed && !inc.fixes.is_empty() {
            match detect_in(&self.units, external_ref) {
                Ok(incident::settle::Detector::Quiet) => Detector::Quiet,
                Ok(incident::settle::Detector::Firing(d)) => Detector::Firing(d),
                Ok(incident::settle::Detector::NoProbe) => Detector::NoProbe,
                Err(e) => Detector::Err(e),
            }
        } else {
            Detector::NoProbe
        };
        let fixes: Vec<String> = inc.fixes.iter().map(|f| f.id.clone()).collect();
        Reading {
            id: inc.id.clone(),
            landings,
            detector,
            cleared,
            clear_err,
            fired: incident::settle::fired_label(&fixes),
        }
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use runtime::ports::VirtualClock;
    use runtime::units::{ScriptedUnits, UnitFacts, UnitState};

    use super::*;

    fn commit(repo: &std::path::Path, message: &str) -> String {
        testkit::git(repo, &["commit", "-q", "--allow-empty", "-m", message]);
        testkit::git(repo, &["rev-parse", "HEAD"])
    }

    fn checkout(root: &std::path::Path, name: &str) -> std::path::PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        testkit::git(&dir, &["init", "-q", "-b", "main"]);
        dir
    }

    /// A home repository whose release is at `sp-first`, with `sp-second` landed after it, and a
    /// second repository holding `sp-away`.
    fn reads(failed_unit: bool) -> Reads {
        let root = testkit::TempDir::new("settle-reads");
        let (home, away) = (checkout(root.path(), "home"), checkout(root.path(), "away"));
        let release = {
            commit(&home, "sp-first: landed");
            testkit::git(&home, &["log", "-1", "--format=%H"])
        };
        commit(&home, "sp-second: landed");
        commit(&away, "sp-away: landed");
        let map = format!(
            "home | {} | push | main | | | \naway | {} | push | main | | | ",
            home.display(),
            away.display()
        );
        let units = ScriptedUnits::new(Arc::new(VirtualClock::new(0)));
        if failed_unit {
            units.install(
                "u.service",
                UnitFacts {
                    state: UnitState::Failed,
                    ..UnitFacts::absent()
                },
            );
        }
        std::mem::forget(root);
        Reads {
            registry: spira_config::repos::Registry::new(Some(&map), &BTreeMap::new(), &home),
            home_repo: "home".into(),
            release_sha: Some(release),
            units: Ok(Box::new(units)),
        }
    }

    fn fix(id: &str, state: &str, repo: Option<&str>) -> LookFix {
        LookFix {
            id: id.into(),
            target: id.into(),
            repo: repo.map(String::from),
            by: None,
            state: state.into(),
        }
    }

    fn inc(fixes: Vec<LookFix>) -> LookInc {
        LookInc {
            id: "sp-inc".into(),
            external_ref: "incident:u.service".into(),
            fixes,
            ..LookInc::default()
        }
    }

    #[test_id(tuijckw)]
    #[test]
    fn a_fix_landed_before_the_release_is_in_force_one_after_it_is_on_the_base_and_another_repositorys_stands(
    ) {
        let r = reads(false).reading(&inc(vec![
            fix("sp-first", "LANDED", Some("")),
            fix("sp-second", "LANDED", Some("")),
            fix("sp-away", "LANDED", Some("away")),
        ]));
        let kinds: Vec<&str> = r
            .landings
            .iter()
            .map(|l| match l {
                Landing::InForce(_) => "in force",
                Landing::OnBase(_) => "on base",
                Landing::NotInRelease => "none",
                Landing::Err(_) => "error",
            })
            .collect();
        assert_eq!(
            kinds,
            ["in force", "on base", "in force"],
            "the second fix is not in the release, the third is in a repository with none: {r:?}"
        );
    }

    #[test_id(t7i2keo)]
    #[test]
    fn a_fix_not_landed_ends_the_reading_and_the_detector_is_not_asked() {
        let r = reads(true).reading(&inc(vec![
            fix("sp-first", "WORKING", Some("")),
            fix("sp-first", "LANDED", Some("")),
        ]));
        assert_eq!(r.landings, [Landing::NotInRelease]);
        assert_eq!(r.detector, Detector::NoProbe);
        let missing = reads(false).reading(&inc(vec![fix("sp-first", "LANDED", None)]));
        assert!(
            matches!(&missing.landings[..], [Landing::Err(e)] if e.contains("sp-first not found"))
        );
    }

    #[test_id(tq5x1x8)]
    #[test]
    fn a_dropped_fix_does_not_end_the_reading_and_the_detector_is_read_once_every_fix_has_landed() {
        let r = reads(true).reading(&inc(vec![
            fix("sp-dropped", "DROPPED", Some("")),
            fix("sp-first", "LANDED", Some("")),
        ]));
        assert_eq!(r.landings.len(), 2, "{r:?}");
        assert_eq!(r.detector, Detector::Firing("u.service is failed".into()));
        let none = reads(false).reading(&inc(vec![]));
        assert_eq!(
            none.detector,
            Detector::NoProbe,
            "an incident with no fix reads no detector"
        );
    }

    #[test_id(to4lgeo)]
    #[test]
    fn the_label_a_persisting_alarm_carries_names_the_fix_set_whatever_its_order() {
        let a = reads(false).reading(&inc(vec![
            fix("sp-b", "WORKING", Some("")),
            fix("sp-a", "WORKING", Some("")),
        ]));
        assert_eq!(
            a.fired,
            incident::settle::fired_label(&["sp-a".into(), "sp-b".into()])
        );
        assert!(
            a.fired.len() > incident::settle::FIRED_LABEL_PREFIX.len(),
            "{}",
            a.fired
        );
    }
}
