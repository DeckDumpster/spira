//! `units.releases`, for `release-skew-check`: which release each active `spira-*` unit runs, and
//! when `current` was last repointed.

use std::path::Path;

use deciders::release_skew_check::{Seen, Unit};
use runtime::units::{UnitDetail, UnitState};

use crate::sentinel::Env;

pub const FACT: &str = "units.releases";

fn release_of(u: &UnitDetail) -> Option<&str> {
    u.environment
        .iter()
        .find_map(|e| e.trim_matches(['"', '\'']).strip_prefix("SPIRA_RELEASE="))
}

/// The release's last path segment, its link resolved where `resolve` can.
fn release_name(raw: &str, resolve: impl Fn(&str) -> Option<String>) -> String {
    let r = raw.trim_end_matches('/');
    let resolved = resolve(r);
    let r = resolved.as_deref().unwrap_or(r).trim_end_matches('/');
    r.rsplit('/').next().unwrap_or(r).to_string()
}

/// The mtime of the `current` symlink beside the first release root a unit names.
fn activation_time(units: &[UnitDetail]) -> Option<i64> {
    use std::os::unix::fs::MetadataExt;
    let root = units.iter().find_map(release_of)?;
    let parent = Path::new(root.trim_end_matches('/')).parent()?;
    std::fs::symlink_metadata(parent.join(spira_config::release_skew::CURRENT))
        .ok()
        .map(|m| m.mtime())
}

/// The active units among `listed` that name a release.
pub fn units(listed: Vec<UnitDetail>) -> (Vec<Unit>, Option<i64>) {
    let active: Vec<UnitDetail> = listed
        .into_iter()
        .filter(|u| u.state == UnitState::Active)
        .collect();
    let canonical = |p: &str| {
        std::fs::canonicalize(p)
            .ok()
            .map(|c| c.to_string_lossy().into_owned())
    };
    let named = active
        .iter()
        .filter_map(|u| {
            release_of(u).map(|r| Unit {
                name: u.name.clone(),
                release: release_name(r, canonical),
                started: u.since_ms.map(|ms| (ms / 1000) as i64),
                dwarf: runtime::units::is_dwarf_unit(&u.name),
            })
        })
        .collect();
    (named, activation_time(&active))
}

pub fn read(env: &Env) -> Result<String, String> {
    let listed = runtime::units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref())
        .list("spira-*")
        .map_err(|e| format!("{FACT}: cannot list units: {}", e.0))?;
    let (units, activated) = units(listed);
    let limit = |key: &str, default: i64| {
        (env.getenv)(key)
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default)
    };
    super::said(
        FACT,
        &Seen {
            units,
            activated,
            max_secs: limit("SPIRA_RELEASE_SKEW_MAX_SECS", 3600),
            dwarf_max_secs: limit("SPIRA_RELEASE_SKEW_DWARF_MAX_SECS", 14400),
            noted: watchtower::incident::noted(Path::new(&(env.cfg)("SPIRA_RUN")?)),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(name: &str, state: UnitState, release: &str, since_ms: u64) -> UnitDetail {
        UnitDetail {
            state,
            since_ms: Some(since_ms),
            environment: vec![format!("SPIRA_RELEASE={release}")],
            ..UnitDetail::absent(name)
        }
    }

    #[test_id(tx84xg3)]
    #[test]
    fn active_units_name_their_resolved_release_and_the_activation_is_the_current_links_mtime() {
        let dir = testkit::TempDir::new("source-units-releases");
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let tree = dir.path().join(&a);
        std::fs::create_dir(&tree).unwrap();
        let current = dir.path().join(spira_config::release_skew::CURRENT);
        std::os::unix::fs::symlink(&tree, &current).unwrap();
        let listed = vec![
            unit(
                "spira-dwarf-x.service",
                UnitState::Active,
                &format!("{}/", current.display()),
                7_000,
            ),
            unit(
                "spira-other.service",
                UnitState::Active,
                &dir.path().join(&b).display().to_string(),
                9_000,
            ),
            unit(
                "spira-gone.service",
                UnitState::Inactive,
                &tree.display().to_string(),
                1,
            ),
            UnitDetail {
                state: UnitState::Active,
                ..UnitDetail::absent("spira-plain.service")
            },
        ];
        let (named, activated) = units(listed);
        assert_eq!(
            named
                .iter()
                .map(|u| (u.name.as_str(), u.release.as_str(), u.started, u.dwarf))
                .collect::<Vec<_>>(),
            [
                ("spira-dwarf-x.service", a.as_str(), Some(7), true),
                ("spira-other.service", b.as_str(), Some(9), false),
            ]
        );
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            activated,
            Some(std::fs::symlink_metadata(&current).unwrap().mtime())
        );
        let elsewhere = dir.path().join("elsewhere").join(&a);
        let (_, none) = units(vec![unit(
            "spira-x.service",
            UnitState::Active,
            &elsewhere.display().to_string(),
            1,
        )]);
        assert_eq!(none, None);
    }
}
