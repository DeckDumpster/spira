//! `cgroup.build-cpu`, for `sccache-wedge-check`: each live `spira-*` build unit's cgroup CPU
//! counter and process count.

use std::path::Path;

use deciders::sccache_wedge_check::{BuildUnit, Seen};
use runtime::units::{self, UnitHandle, UnitState};

use crate::sentinel::Env;

pub const FACT: &str = "cgroup.build-cpu";

fn is_build_unit(name: &str) -> bool {
    units::is_round_or_gate_scope(name)
        || units::is_dwarf_unit(name)
        || ["gate.worker", "batcher", "batcher.local"]
            .iter()
            .any(|t| units::glob_match(&units::task_glob(t), name))
}

fn live(state: UnitState) -> bool {
    matches!(
        state,
        UnitState::Active | UnitState::Activating | UnitState::Deactivating
    )
}

/// The live build units among `listed` that have a cgroup, counted under `root`.
pub fn build_units(
    listed: Vec<(String, UnitState)>,
    control_group: impl Fn(&str) -> Option<String>,
    root: &Path,
) -> Vec<BuildUnit> {
    listed
        .into_iter()
        .filter(|(name, state)| live(*state) && is_build_unit(name))
        .filter_map(|(name, _)| {
            let cg = control_group(&name).filter(|c| !c.is_empty())?;
            let c = spira_otel::cgroup::read(&root.join(cg.trim_start_matches('/')));
            Some(BuildUnit {
                name,
                cpu_usec: c.cpu_usec,
                pids_current: c.pids_current,
            })
        })
        .collect()
}

pub fn read(env: &Env) -> Result<String, String> {
    let host = units::host((env.getenv)("SPIRA_SYSTEMCTL").as_deref());
    let listed = host
        .live_states("spira-*")
        .map_err(|e| format!("{FACT}: cannot list units: {}", e.0))?;
    let root = (env.getenv)("SPIRA_CGROUP_ROOT")
        .unwrap_or_else(|| system_paths::SYS_FS_CGROUP.to_string());
    let units = build_units(
        listed,
        |name| {
            host.detail(&UnitHandle::named(name))
                .ok()
                .and_then(|d| d.control_group)
        },
        Path::new(&root),
    );
    let mins = (env.getenv)("SPIRA_SCCACHE_WEDGE_MINS")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(10);
    super::said(
        FACT,
        &Seen {
            units,
            stale_secs: mins * 60,
            server: format!("{}.service", spira_config::build::SERVER_UNIT),
            noted: watchtower::incident::noted(Path::new(&(env.cfg)("SPIRA_RUN")?)),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ti8o5q2)]
    #[test]
    fn live_build_units_with_a_cgroup_are_counted_and_others_are_left_out() {
        let dir = testkit::TempDir::new("source-build-cpu");
        let cg = dir.path().join("user.slice").join("build");
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::write(cg.join("cpu.stat"), "usage_usec 4242\nuser_usec 1\n").unwrap();
        std::fs::write(cg.join("pids.current"), "3\n").unwrap();
        let batcher = units::task_glob("batcher").replace('*', "1");
        let dwarf = format!("{}x.service", units::DWARF_PREFIX);
        let listed = vec![
            (batcher.clone(), UnitState::Active),
            (dwarf.clone(), UnitState::Deactivating),
            ("spira-sentinel.service".to_string(), UnitState::Active),
            (
                format!("{}y.service", units::DWARF_PREFIX),
                UnitState::Inactive,
            ),
            (
                format!("{}z.service", units::DWARF_PREFIX),
                UnitState::Active,
            ),
        ];
        let found = build_units(
            listed,
            |name| {
                Some(
                    if name.ends_with("z.service") {
                        ""
                    } else {
                        "user.slice/build"
                    }
                    .into(),
                )
            },
            dir.path(),
        );
        assert_eq!(
            found,
            [
                BuildUnit {
                    name: batcher.clone(),
                    cpu_usec: 4242,
                    pids_current: 3
                },
                BuildUnit {
                    name: dwarf.clone(),
                    cpu_usec: 4242,
                    pids_current: 3
                },
            ]
        );
    }
}
