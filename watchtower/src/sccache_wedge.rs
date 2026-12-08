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
            Rig {
                dir: testkit::TempDir::new("wt-sccache-units"),
                units: Arc::new(ScriptedUnits::new(Arc::new(ports::VirtualClock::new(0)))),
            }
        }
        fn cfg(&self) -> Cfg {
            Cfg {
                stale_secs: STALE,
                units: self.units.clone(),
                cgroup_root: self.dir.join("cg").to_string_lossy().into_owned(),
            }
        }
        fn unit(&self, name: &str, usec: u64, pids: u64) {
            let cg = self.dir.join("cg").join(name);
            std::fs::create_dir_all(&cg).unwrap();
            std::fs::write(
                cg.join("cpu.stat"),
                format!("usage_usec {usec}\nuser_usec 1\n"),
            )
            .unwrap();
            std::fs::write(cg.join("pids.current"), format!("{pids}\n")).unwrap();
            let mut d = UnitDetail::from_facts(
                name,
                &UnitFacts {
                    state: UnitState::Active,
                    ..UnitFacts::absent()
                },
            );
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
        units::unit_name("gate.worker", "1").unwrap()
    }

    #[test_id(tbsf1vu)]
    #[test]
    fn with_no_live_unit_the_check_reads_nothing() {
        let rig = Rig::new();
        let mut seen = Seen::new();
        let before = ports::thread_read_calls().unwrap();
        assert_eq!(rig.pass(0, &mut seen), Vec::<String>::new());
        assert_eq!(
            ports::read_calls_since(before),
            Some(0),
            "an idle host is not read"
        );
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
        assert!(
            matches!(&said[..], [one] if one.starts_with("watchtower: sccache-wedge-check — WEDGED (") && one.contains(&name) && one.contains("10m flat")),
            "{said:?}"
        );
    }

    #[test_id(twxloc5)]
    #[test]
    fn each_answer_of_the_check_is_kept_for_the_gate_death_evidence() {
        let rig = Rig::new();
        let mut seen = Seen::new();
        let name = gate_worker();
        rig.unit(&name, 5_000_000, 3);
        rig.pass(1000, &mut seen);
        rig.pass(1000 + STALE, &mut seen);
        let kept =
            std::fs::read_to_string(spira_config::gate_death::ledger_sccache(&rig.dir)).unwrap();
        let rows: Vec<Vec<&str>> = kept.lines().map(|l| l.split('\t').collect()).collect();
        assert_eq!(rows.len(), 2, "{kept}");
        assert_eq!((rows[0][1], rows[1][1]), ("healthy", "wedged"));
        assert!(rows[1][2].contains(&name), "{kept}");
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
        assert_eq!(
            rig.pass(1000 + STALE, &mut seen),
            Vec::<String>::new(),
            "CPU moved"
        );

        let mut seen = Seen::new();
        rig.unit(&name, 5_000_000, 0);
        rig.pass(1000, &mut seen);
        assert_eq!(
            rig.pass(1000 + STALE, &mut seen),
            Vec::<String>::new(),
            "no processes"
        );

        let mut seen = Seen::new();
        rig.unit("spira-run-sentinel-pass-1.service", 5_000_000, 3);
        rig.pass(1000, &mut seen);
        assert_eq!(
            rig.pass(1000 + STALE, &mut seen),
            Vec::<String>::new(),
            "not a build unit"
        );
    }

    #[test_id(tbk1pp7)]
    #[test]
    fn every_class_of_build_unit_is_watched() {
        let rig = Rig::new();
        let mut seen = Seen::new();
        let names = [
            units::unit_name("gate.worker", "1").unwrap(),
            units::unit_name("batcher", "1").unwrap(),
            units::unit_name("batcher.local", "1").unwrap(),
            format!("{}.scope", units::round_scope_unit("r", "round", "t")),
            format!("{}.scope", units::gate_quota_scope_unit(7)),
            format!("{}x.service", units::DWARF_PREFIX),
            units::unit_name(units::DWARF_TASK, "1").unwrap(),
        ];
        for n in &names {
            rig.unit(n, 1, 1);
        }
        rig.pass(0, &mut seen);
        let said = rig.pass(STALE, &mut seen);
        assert_eq!(said.len(), 1, "{said:?}");
        for n in &names {
            assert!(said[0].contains(n.as_str()), "{n} missing from {said:?}");
        }
    }

    #[test_id(t53b1ej)]
    #[test]
    fn a_wedge_restarts_the_server_unit_and_raises_the_alarm_and_a_quiet_pass_clears_it() {
        let rig = Rig::new();
        let server = format!("{}.service", spira_config::build::SERVER_UNIT);
        rig.units.install(
            &server,
            UnitFacts {
                state: UnitState::Active,
                ..UnitFacts::absent()
            },
        );
        let cfg = rig.cfg();
        let name = gate_worker();
        rig.unit(&name, 1, 2);
        let mut seen = Seen::new();
        incident::recorder::start();
        crate::log::capture::start();
        run(0, &rig.dir, "db", "spira", &cfg, &mut seen);
        run(STALE, &rig.dir, "db", "spira", &cfg, &mut seen);
        crate::log::capture::take();
        assert_eq!(rig.units.calls(), [format!("restart {server}")]);
        let raised = incident::recorder::raised_text();
        assert!(
            raised.starts_with("incident:sccache-wedge|2|SCCACHE WEDGED: server restarted\n"),
            "{raised}"
        );
        std::fs::write(
            rig.dir.join("incident-alarms.tsv"),
            "incident:sccache-wedge\t1000\n",
        )
        .unwrap();
        rig.unit(&name, 2, 2);
        run(STALE + 1, &rig.dir, "db", "spira", &cfg, &mut seen);
        assert!(incident::recorder::calls().iter().any(
            |c| matches!(c, incident::recorder::Call::Cleared(r) if r == "incident:sccache-wedge")
        ));
    }
}
