//! `drift.read`, for `drift-check`: the checkout target, the checkout, unit and bulk-disk drift
//! probes' verdicts, whether `unit-drift` is suspended, and the held alarms.

use std::path::Path;

use deciders::drift_check::{Probed, Seen};
use install::checkout_drift::Probe;

use crate::sentinel::Env;

pub const FACT: &str = "drift.read";

/// The checkout the probe reads: the named repository, else the release in force.
pub fn checkout_target(repo: Option<String>, release: Option<String>) -> Option<String> {
    repo.filter(|r| !r.is_empty())
        .or_else(|| release.filter(|r| !r.is_empty()))
}

/// A directory without `.git` is a release tree, which git status cannot read.
pub fn is_retired_release(target: &Path) -> bool {
    target.is_dir() && !target.join(".git").exists()
}

fn probed(p: Probe) -> Probed {
    match p {
        Probe::Clean => Probed::Clean,
        Probe::Drift(t) => Probed::Drift(t),
        Probe::Unreadable => Probed::Unreadable,
        Probe::NoAnswer => Probed::NoAnswer,
    }
}

fn units() -> Probed {
    use install::unit_drift::{default_unit_dir, units_drift, UnitDrift};
    match units_drift(&default_unit_dir()) {
        UnitDrift::Clean => Probed::Clean,
        UnitDrift::Drift(t) => Probed::Drift(t),
        UnitDrift::Unreadable => Probed::Unreadable,
    }
}

pub fn read(env: &Env) -> Result<String, String> {
    let target = checkout_target((env.getenv)("SPIRA_REPO"), (env.getenv)("SPIRA_RELEASE"))
        .unwrap_or_default();
    let retired = !target.is_empty() && is_retired_release(Path::new(&target));
    let checkout = if retired || target.is_empty() {
        Probed::Unreadable
    } else {
        probed(install::checkout_drift::checkout(&target))
    };
    let bdi = probed(install::bdi_drift::bdi_drift(
        &(env.cfg)("SPIRA_BDI_CAPPED")?,
        &(env.cfg)("SPIRA_BDI_MAX_RATIO")?,
        Path::new(&(env.cfg)("SPIRA_BDI_SYSFS")?),
    ));
    let run = (env.cfg)("SPIRA_RUN")?;
    super::said(
        FACT,
        &Seen {
            target,
            retired,
            checkout,
            units: units(),
            bdi,
            units_suspended: watchtower::ctrl_gate::condition_suspended("unit-drift"),
            noted: watchtower::incident::noted(Path::new(&run)),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ti6gn4u)]
    #[test]
    fn a_directory_without_git_is_a_retired_release_and_a_checkout_or_nothing_is_not() {
        let dir = testkit::TempDir::new("source-drift");
        let release = dir.path().join("release");
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::create_dir_all(checkout.join(".git")).unwrap();
        assert!(is_retired_release(&release));
        assert!(!is_retired_release(&checkout));
        assert!(!is_retired_release(&dir.path().join("absent")));
    }

    #[test_id(tnlf131)]
    #[test]
    fn the_target_is_the_named_repository_else_the_release_and_an_empty_one_is_none() {
        let some = |s: &str| Some(s.to_string());
        assert_eq!(checkout_target(some("r"), some("x")), some("r"));
        assert_eq!(checkout_target(some(""), some("x")), some("x"));
        assert_eq!(checkout_target(None, some("")), None);
    }
}
