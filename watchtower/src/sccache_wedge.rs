//! `--sccache-wedge-check` — a wedged sccache server leaves every build blocked on its socket
//! at zero CPU while nothing times out. A live build unit with processes whose cgroup CPU
//! counter has not moved for the bound is the stall; the remedy is `sccache --stop-server`,
//! after which the next client starts a fresh server.

use crate::incident::{self, Finding};
use crate::log::log;
use runtime::units::{self, UnitHandle, UnitState, Units};
use spira_config::bounded::Counted as _;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

pub struct Cfg {
    pub sccache: String,
    pub stale_secs: i64,
    pub cmd_timeout_secs: u64,
    pub units: Arc<dyn Units>,
    pub cgroup_root: String,
}

/// Unit name → (`usage_usec`, epoch second that value was first seen).
pub type Seen = BTreeMap<String, (u64, i64)>;

fn is_build_unit(name: &str) -> bool {
    units::is_round_or_gate_scope(name)
        || units::is_dwarf_unit(name)
        || ["gate.worker", "batcher", "batcher.local"].iter().any(|t| units::glob_match(&units::task_glob(t), name))
}

fn live(state: UnitState) -> bool {
    matches!(state, UnitState::Active | UnitState::Activating | UnitState::Deactivating)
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
        let Some(cg) = cfg.units.detail(&UnitHandle::named(&name)).ok().and_then(|d| d.control_group).filter(|c| !c.is_empty()) else { continue };
        let c = spira_otel::cgroup::read(&Path::new(&cfg.cgroup_root).join(cg.trim_start_matches('/')));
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

fn sccache(cfg: &Cfg, arg: &str) -> String {
    let out = Command::new("timeout").arg(cfg.cmd_timeout_secs.to_string()).arg(&cfg.sccache).arg(arg).counted().output();
    match out {
        Ok(o) => {
            let mut s = String::from_utf8_lossy(&o.stdout).into_owned();
            s.push_str(&String::from_utf8_lossy(&o.stderr));
            format!("exit {}\n{}", o.status.code().map_or("signal".to_string(), |c| c.to_string()), s.trim_end())
        }
        Err(e) => format!("could not run {}: {e}", cfg.sccache),
    }
}

pub fn run(now: i64, run_dir: &Path, db: &str, home_repo: &str, cfg: &Cfg, seen: &mut Seen) {
    let Some(flat) = flat_units(now, cfg, seen) else {
        log("watchtower: sccache-wedge-check — skipped: units cannot be listed");
        return;
    };
    if flat.is_empty() {
        incident::clear_ended(run_dir, |r| r == "incident:sccache-wedge");
        return;
    }
    let named = flat.iter().map(|(u, s)| format!("{u} ({}m flat)", s / 60)).collect::<Vec<_>>().join(", ");
    log(&format!("watchtower: sccache-wedge-check — WEDGED ({named}); stopping server"));
    let stats = sccache(cfg, "--show-stats");
    let stop = sccache(cfg, "--stop-server");
    let body = format!(
        "Build unit(s) with live processes have used no CPU for the bound: {named}. The cache server is wedged and every Rust build stalls behind it. The server was restarted with `sccache --stop-server`; the next client starts a fresh one.\n\n--show-stats before restart:\n{stats}\n\n--stop-server:\n{stop}\n"
    );
    let f = Finding::new(db, home_repo, "SCCACHE WEDGED: server restarted", &body)
        .priority(2)
        .reference("incident:sccache-wedge")
        .cause("sccache-wedge");
    incident::alarm(&f);
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::units::{ScriptedUnits, UnitDetail, UnitFacts};

    const STALE: i64 = 600;

    struct Rig {
        dir: testkit::TempDir,
        units: Arc<ScriptedUnits>,
    }

    impl Rig {
        fn new() -> Rig {
            Rig { dir: testkit::TempDir::new("wt-sccache-units"), units: Arc::new(ScriptedUnits::new(Arc::new(ports::VirtualClock::new(0)))) }
        }
        fn cfg(&self) -> Cfg {
            Cfg { sccache: "nonexistent/sccache".into(), stale_secs: STALE, cmd_timeout_secs: 1, units: self.units.clone(), cgroup_root: self.dir.join("cg").to_string_lossy().into_owned() }
        }
        fn unit(&self, name: &str, usec: u64, pids: u64) {
            let cg = self.dir.join("cg").join(name);
            std::fs::create_dir_all(&cg).unwrap();
            std::fs::write(cg.join("cpu.stat"), format!("usage_usec {usec}\nuser_usec 1\n")).unwrap();
            std::fs::write(cg.join("pids.current"), format!("{pids}\n")).unwrap();
            let mut d = UnitDetail::from_facts(name, &UnitFacts { state: UnitState::Active, ..UnitFacts::absent() });
            d.control_group = Some(format!("/{name}"));
            self.units.install_detail(d);
        }
        fn pass(&self, now: i64, seen: &mut Seen) -> Vec<String> {
            incident::recorder::start();
            crate::log::capture::start();
            run(now, &self.dir, "db", "spira", &self.cfg(), seen);
            crate::log::capture::take()
        }
    }

    fn gate_worker() -> String {
        units::task_glob("gate.worker").replace('*', "1")
    }

    #[test_id(tbsf1vu)]
    #[test]
    fn with_no_live_unit_the_check_reads_nothing() {
        let rig = Rig::new();
        let mut seen = Seen::new();
        let before = ports::thread_read_calls().unwrap();
        assert_eq!(rig.pass(0, &mut seen), Vec::<String>::new());
        assert_eq!(ports::read_calls_since(before), Some(0), "an idle host is not read");
    }

    #[test_id(t6jmab0)]
    #[test]
    fn a_build_unit_with_flat_cpu_and_processes_is_a_wedge_named_by_unit() {
        let rig = Rig::new();
        let mut seen = Seen::new();
        let name = gate_worker();
        rig.unit(&name, 5_000_000, 3);
        assert_eq!(rig.pass(1000, &mut seen), Vec::<String>::new());
        let said = rig.pass(1000 + STALE, &mut seen);
        assert!(matches!(&said[..], [one] if one.starts_with("watchtower: sccache-wedge-check — WEDGED (") && one.contains(&name) && one.contains("10m flat")), "{said:?}");
    }

    #[test_id(tev8m8z)]
    #[test]
    fn cpu_use_no_processes_or_a_non_build_unit_is_not_a_wedge() {
        let rig = Rig::new();
        let name = gate_worker();

        let mut seen = Seen::new();
        rig.unit(&name, 5_000_000, 3);
        rig.pass(1000, &mut seen);
        rig.unit(&name, 5_000_001, 3);
        assert_eq!(rig.pass(1000 + STALE, &mut seen), Vec::<String>::new(), "CPU moved");

        let mut seen = Seen::new();
        rig.unit(&name, 5_000_000, 0);
        rig.pass(1000, &mut seen);
        assert_eq!(rig.pass(1000 + STALE, &mut seen), Vec::<String>::new(), "no processes");

        let mut seen = Seen::new();
        rig.unit("spira-run-sentinel-pass-1.service", 5_000_000, 3);
        rig.pass(1000, &mut seen);
        assert_eq!(rig.pass(1000 + STALE, &mut seen), Vec::<String>::new(), "not a build unit");
    }
}
