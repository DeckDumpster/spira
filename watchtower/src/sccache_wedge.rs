//! `--sccache-wedge-check` — a wedged sccache server leaves every build blocked on its socket
//! at zero CPU while nothing times out. A live build unit with processes whose cgroup CPU
//! counter has not moved for the bound is the stall; the remedy is a restart of the server's
//! unit, the one server on the box.

use crate::incident::{self, Finding};
use crate::log::log;
use runtime::units::{self, UnitHandle, UnitState, Units};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

pub struct Cfg {
    pub stale_secs: i64,
    pub units: Arc<dyn Units>,
    pub cgroup_root: String,
}

/// Unit name → (`usage_usec`, epoch second that value was first seen).
pub type Seen = BTreeMap<String, (u64, i64)>;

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

/// Updates `seen` from the live build units and returns (unit, seconds flat) for each that
/// has processes and no CPU use across the bound. `None` when units cannot be listed.
fn flat_units(now: i64, cfg: &Cfg, seen: &mut Seen) -> Option<Vec<(String, i64)>> {
    let listed = cfg.units.live_states("spira-*").ok()?;
    let mut kept = Seen::new();
    let mut flat = Vec::new();
    for (name, state) in listed {
        if !live(state) || !is_build_unit(&name) {
            continue;
        }
        let Some(cg) = cfg
            .units
            .detail(&UnitHandle::named(&name))
            .ok()
            .and_then(|d| d.control_group)
            .filter(|c| !c.is_empty())
        else {
            continue;
        };
        let c =
            spira_otel::cgroup::read(&Path::new(&cfg.cgroup_root).join(cg.trim_start_matches('/')));
        let since = match seen.get(&name) {
            Some(&(usec, at)) if usec == c.cpu_usec => at,
            _ => now,
        };
        kept.insert(name.clone(), (c.cpu_usec, since));
        if c.pids_current > 0 && now - since >= cfg.stale_secs {
            flat.push((name, now - since));
        }
    }
    *seen = kept;
    Some(flat)
}

pub fn run(now: i64, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg, seen: &mut Seen) {
    let Some(flat) = flat_units(now, cfg, seen) else {
        log("watchtower: sccache-wedge-check — skipped: units cannot be listed");
        return;
    };
    let named = flat
        .iter()
        .map(|(u, s)| format!("{u} ({}m flat)", s / 60))
        .collect::<Vec<_>>()
        .join(", ");
    spira_config::gate_death::note_sccache(
        &spira_config::gate_death::ledger_sccache(run_dir),
        u64::try_from(now).unwrap_or(0),
        !flat.is_empty(),
        &named,
    );
    if flat.is_empty() {
        incident::clear_ended(run_dir, |r| r == "incident:sccache-wedge");
        return;
    }
    let unit = format!("{}.service", spira_config::build::SERVER_UNIT);
    log(&format!(
        "watchtower: sccache-wedge-check — WEDGED ({named}); restarting {unit}"
    ));
    let restarted = match cfg.units.restart(&UnitHandle::named(&unit)) {
        Ok(()) => "restarted".to_string(),
        Err(e) => format!("restart failed: {}", e.0),
    };
    let body = format!(
        "Build unit(s) with live processes have used no CPU for the bound: {named}. The cache server is wedged and every Rust build stalls behind it. The unit {unit} that runs it was restarted: {restarted}.\n"
    );
    let f = Finding::new(db, home_repo, "SCCACHE WEDGED: server restarted", &body)
        .priority(2)
        .reference("incident:sccache-wedge")
        .cause("sccache-wedge");
    incident::alarm(&f);
}
