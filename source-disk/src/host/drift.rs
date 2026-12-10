//! `drift.read`, for `drift-check`: the checkout target, the checkout, unit and bulk-disk drift
//! probes' verdicts, whether `unit-drift` is suspended, and the held alarms.

use std::path::Path;

use deciders::drift_check::{Probed, Seen};
use install::checkout_drift::Probe;
use install::unit_drift::UnitDrift;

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

/// A process that is not the release in force gives no unit verdict; one whose own release
/// cannot be placed (not run from a release tree) judges as it always has.
pub fn units_verdict(
    own: Option<&str>,
    in_force: Option<&str>,
    judge: impl FnOnce() -> UnitDrift,
) -> Probed {
    match (own, in_force) {
        (_, None) => Probed::Unreadable,
        (Some(own), Some(force)) if own != force => Probed::Outgoing,
        _ => match judge() {
            UnitDrift::Clean => Probed::Clean,
            UnitDrift::Drift(t) => Probed::Drift(t),
            UnitDrift::Unreadable => Probed::Unreadable,
        },
    }
}

fn units() -> Probed {
    use install::unit_drift::{default_unit_dir, units_drift};
    use release::config::{process_env, Config, Flags};
    let Ok(cfg) = Config::resolve(&Flags::default(), &process_env()) else {
        return Probed::Unreadable;
    };
    let own = std::env::current_exe()
        .ok()
        .and_then(|exe| release::activate::release_of_exe(&cfg, &exe));
    units_verdict(
        own.as_deref(),
        release::activate::current(&cfg).as_deref(),
        || units_drift(&default_unit_dir()),
    )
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

    #[test_id(tw5k1zc)]
    #[test]
    fn only_the_release_in_force_gives_a_unit_verdict_and_an_unreadable_current_is_unreadable() {
        let drift = || UnitDrift::Drift("UNSHIPPED u/x.service (y)\n".into());
        let never = || -> UnitDrift { panic!("an outgoing process judges nothing") };
        assert_eq!(units_verdict(Some("a"), Some("b"), never), Probed::Outgoing);
        assert_eq!(
            units_verdict(Some("b"), Some("b"), drift),
            Probed::Drift("UNSHIPPED u/x.service (y)\n".into())
        );
        assert_eq!(
            units_verdict(None, Some("b"), || UnitDrift::Clean),
            Probed::Clean
        );
        assert_eq!(units_verdict(Some("a"), None, never), Probed::Unreadable);
    }

    #[test_id(tz8m4rj)]
    #[test]
    fn an_activation_that_adds_a_unit_pages_nothing_from_either_side_and_a_stray_unit_still_pages()
    {
        use install::unit_drift::units_drift_with;
        let dir = testkit::TempDir::new("drift-activation");
        let (outgoing_ships, incoming_ships) = (["old.service"], ["old.service", "new.service"]);
        let ships = |names: &[&str]| Ok(names.iter().map(|n| n.to_string()).collect());
        let judge = |ships_now: &[&str], own: &str, in_force: &str| {
            units_verdict(Some(own), Some(in_force), || {
                units_drift_with(dir.path(), ships(ships_now), "", "", &|_| false)
            })
        };
        std::fs::write(dir.path().join("old.service"), "").unwrap();
        std::fs::write(dir.path().join("new.service"), "").unwrap();
        for _point in ["installed", "flipped before the restart"] {
            assert_eq!(judge(&outgoing_ships, "a", "b"), Probed::Outgoing);
        }
        assert_eq!(judge(&incoming_ships, "b", "b"), Probed::Clean);
        std::fs::write(dir.path().join("stray.service"), "").unwrap();
        let Probed::Drift(text) = judge(&incoming_ships, "b", "b") else {
            panic!("a unit no release ships must still be drift")
        };
        assert!(text.contains("stray.service"), "{text}");
        assert!(!text.contains("new.service"), "{text}");
        assert_eq!(judge(&outgoing_ships, "a", "b"), Probed::Outgoing);
    }
}
