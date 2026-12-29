//! systemd access and the pure decisions world.sh makes over it — split apart exactly the
//! way world.sh's own `WORLD_LIB=1` split existed for, so a test drives the decision
//! functions directly against fixture state without spawning a process or touching a real
//! systemd (docs/test-plan/instance-lifecycle.md §5).

use std::env;

/// `$SPIRA_SYSTEMCTL`, defaulting to `systemctl` — the same seam name world.sh and
/// sentinel.sh both carry, so one stub covers every caller in a test.
// FORK-EDGE (every runner below): needs Units list-by-glob, unit-file existence, cat, is-enabled,
// show Result/MainPID and starting an installed unit, plus a config-selected test double — seven
// shell suites stub SPIRA_SYSTEMCTL, and a D-Bus backend would act on the live user manager.
pub fn systemctl_bin() -> String {
    env::var("SPIRA_SYSTEMCTL").unwrap_or_else(|_| "systemctl".to_string())
}

/// Run `$SPIRA_SYSTEMCTL --user <args>`, returning trimmed stdout (empty on any failure —
/// world.sh's own calls are all `2>/dev/null` and tolerate a missing systemctl).
pub fn run(args: &[&str]) -> String {
    let mut a = vec!["--user"];
    a.extend_from_slice(args);
    // FORK-EDGE: systemctl, see systemctl_bin.
    spira_config::bounded::bounded(systemctl_bin())
        .args(&a)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Whether `systemctl --user` can reach the user manager at all. `is-system-running` exits
/// nonzero for a merely degraded manager, so only systemctl's own connect failure counts;
/// without this check an unreachable bus reads as every unit being absent.
pub fn bus_unreachable() -> Option<String> {
    // FORK-EDGE: systemctl, see systemctl_bin.
    let o = spira_config::bounded::bounded(systemctl_bin())
        .args(["--user", "is-system-running"])
        .output()
        .ok()?;
    let err = String::from_utf8_lossy(&o.stderr);
    err.contains("Failed to connect")
        .then(|| format!("cannot reach the systemd user bus: {}", err.trim()))
}

/// Run `$SPIRA_SYSTEMCTL --user <args>`, returning only whether it exited zero — for an
/// action (`stop`/`start`) where bash's own `&&` gates the "stopped"/"started" line on the
/// command's exit status, not on any output.
pub fn run_ok(args: &[&str]) -> bool {
    let mut a = vec!["--user"];
    a.extend_from_slice(args);
    // FORK-EDGE: systemctl, see systemctl_bin.
    spira_config::bounded::bounded(systemctl_bin())
        .args(&a)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Same as [`run`] but returning every stdout line, for a `list-units`/`list-unit-files` call.
pub fn run_lines(args: &[&str]) -> Vec<String> {
    let mut a = vec!["--user"];
    a.extend_from_slice(args);
    // FORK-EDGE: systemctl, see systemctl_bin.
    spira_config::bounded::bounded(systemctl_bin())
        .args(&a)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The `list-units` patterns that together name every dwarf unit: the `spira-dwarf-*` units
/// started by name and the units the scheduler's `sentinel-call` starts under the naming rule
/// (`runtime::units::dwarf_globs`).
pub fn dwarf_globs() -> Vec<String> {
    runtime::units::dwarf_globs().to_vec()
}

/// Parse `list-units` lines into the live dwarf units, by either name. Header-less,
/// column-split: first field is the unit, the third is ACTIVE; liveness is
/// `runtime::units::is_live_dwarf`, the rule the fleet ceiling counts by.
pub fn parse_dwarf_units(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .filter_map(|l| runtime::units::live_dwarf_in_list_line(l))
        .map(str::to_string)
        .collect()
}

/// dwarves.sh's "live now": the live dwarves among `list-units` lines over [`dwarf_globs`].
pub fn count_live_dwarves(lines: &[String]) -> usize {
    parse_dwarf_units(lines).len()
}

/// Live dwarves according to systemd — the authority; a /proc argv scan is blind to any
/// dwarf whose command line is not the script path.
pub fn live_dwarf_units() -> Vec<String> {
    let globs = dwarf_globs();
    let mut args = vec!["list-units"];
    args.extend(globs.iter().map(String::as_str));
    args.extend(["--no-legend", "--plain", "--no-pager"]);
    parse_dwarf_units(&run_lines(&args))
}

/// `is-active` / `is-enabled`-style column 1 of a `list-units --no-legend` line.
pub fn first_field(line: &str) -> Option<&str> {
    line.split_whitespace().next()
}

/// A timer subject, stripped of `.timer` and, if present, its instance suffix — the
/// normalisation applied before comparing against a ctrl suspension key.
pub fn subject_of(timer: &str, instance_suffix_bare: &str) -> String {
    let base = timer.strip_suffix(".timer").unwrap_or(timer);
    if instance_suffix_bare.is_empty() {
        base.to_string()
    } else {
        base.strip_suffix(&format!("-{instance_suffix_bare}"))
            .unwrap_or(base)
            .to_string()
    }
}

/// The three planes a unit can belong to, declared by the unit itself as `Plane=` in an
/// `[X-Spira]` section (systemd ignores `X-` sections), never listed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Plane {
    Work,
    Observability,
    Maintenance,
}

pub const PLANES: [Plane; 3] = [Plane::Work, Plane::Observability, Plane::Maintenance];

impl Plane {
    pub fn name(self) -> &'static str {
        match self {
            Plane::Work => "work",
            Plane::Observability => "observability",
            Plane::Maintenance => "maintenance",
        }
    }

    pub fn parse(s: &str) -> Option<Plane> {
        PLANES.into_iter().find(|p| p.name() == s.trim())
    }
}

/// The `Plane=` a unit file's text declares in its `[X-Spira]` section. A unit that
/// declares none — or a value no plane has — is `None`; callers treat that as `Work`, so a
/// forgotten declaration is stopped by a halt rather than left running unseen.
pub fn plane_from_unit_text(text: &str) -> Option<Plane> {
    let mut in_section = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_section = line == "[X-Spira]";
        } else if in_section {
            if let Some(v) = line.strip_prefix("Plane=") {
                return Plane::parse(v);
            }
        }
    }
    None
}

/// The active service units a stop acts on: in a halted plane, neither Loom nor a kept unit.
pub fn stoppable_work_units(
    listing: &[String],
    sfx: &str,
    planes: &std::collections::BTreeSet<Plane>,
    plane_of: impl Fn(&str) -> Plane,
) -> Vec<String> {
    listing
        .iter()
        .filter_map(|l| first_field(l).map(str::to_string))
        .filter(|u| {
            !crate::proc::is_excluded_work_service(u, sfx) && !crate::scheduler::is_kept(u, sfx)
        })
        .filter(|u| planes.contains(&plane_of(u)))
        .collect()
}

/// Stop every unit, reporting each stop that failed; the caller must not announce STOPPED while
/// the returned list is non-empty.
pub fn stop_all(units: &[String], mut stop: impl FnMut(&str) -> bool) -> Vec<String> {
    units.iter().filter(|u| !stop(u)).cloned().collect()
}

pub fn plane_of(unit: &str) -> Plane {
    plane_from_unit_text(&run(&["cat", unit])).unwrap_or(Plane::Work)
}

/// What systemd says of a service a start asked for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ServiceState {
    pub active: String,
    pub sub: String,
    pub job: String,
    pub result: String,
}

impl ServiceState {
    /// The lines of `show -p ActiveState -p SubState -p Job -p Result`.
    pub fn parse(lines: &[String]) -> ServiceState {
        let mut state = ServiceState::default();
        for (key, value) in lines.iter().filter_map(|l| l.split_once('=')) {
            let field = match key {
                "ActiveState" => &mut state.active,
                "SubState" => &mut state.sub,
                "Job" => &mut state.job,
                "Result" => &mut state.result,
                _ => continue,
            };
            *field = value.to_string();
        }
        state
    }

    /// Queued or running its start. A crash loop waiting to restart is not.
    fn starting(&self) -> bool {
        !self.job.is_empty() || (self.active == "activating" && self.sub != "auto-restart")
    }
}

pub fn service_state(unit: &str) -> ServiceState {
    ServiceState::parse(&run_lines(&[
        "show",
        "-p",
        "ActiveState",
        "-p",
        "SubState",
        "-p",
        "Job",
        "-p",
        "Result",
        unit,
    ]))
}

/// Reads each unit after each `pause` until none is still starting or `pause` says the time is
/// up, and returns what to say of each one that is not active.
pub fn not_active(
    units: &[String],
    state: impl Fn(&str) -> ServiceState,
    mut pause: impl FnMut() -> bool,
) -> Vec<String> {
    loop {
        let more = pause();
        let states: Vec<ServiceState> = units.iter().map(|u| state(u)).collect();
        if more && states.iter().any(ServiceState::starting) {
            continue;
        }
        return units
            .iter()
            .zip(states)
            .filter(|(_, s)| s.active != "active" || !s.job.is_empty())
            .map(|(u, s)| {
                let said = if s.starting() {
                    "is still starting".to_string()
                } else {
                    format!(
                        "is not active ({}/{}, Result={})",
                        s.active, s.sub, s.result
                    )
                };
                format!("{u} {said}; check: systemctl --user status {u}")
            })
            .collect();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tbuz8sr)]
    #[test]
    fn parse_dwarf_units_keeps_only_active_dwarf_services() {
        let l: Vec<String> = [
            "spira-dwarf-sp-1.service loaded active running dwarf sp-1",
            "● spira-dwarf-prod-sp-2.service loaded failed failed dwarf sp-2",
            "spira-dwarf-sp-3.service loaded activating start dwarf sp-3",
            "spira-loom.service loaded active running loom",
            "inactive",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            parse_dwarf_units(&l),
            vec!["spira-dwarf-sp-1.service", "spira-dwarf-sp-3.service"]
        );
        let own = vec![
            "spira-run-sentinel_2dcall-builder_2d1_2d0.service loaded active running spira task"
                .to_string(),
        ];
        assert_eq!(
            parse_dwarf_units(&own).len(),
            1,
            "a dwarf the scheduler started is a dwarf"
        );
    }

    #[test_id(t64bv48)]
    #[test]
    fn subject_of_strips_timer_and_instance() {
        assert_eq!(subject_of("spira-sweep-prod.timer", "prod"), "spira-sweep");
        assert_eq!(subject_of("spira-sweep.timer", "prod"), "spira-sweep");
        assert_eq!(subject_of("spira-sweep.timer", ""), "spira-sweep");
    }

    #[test_id(tctpam9)]
    #[test]
    fn plane_is_read_from_the_x_spira_section_only() {
        let unit =
            "[Unit]\nPlane=maintenance\n[X-Spira]\nPlane=observability\n[Timer]\nPlane=work\n";
        assert_eq!(plane_from_unit_text(unit), Some(Plane::Observability));
    }

    // covers: UC-instance-lifecycle-41
    #[test_id(tzqqlxm)]
    #[test]
    fn a_stop_takes_work_units_but_never_loom_or_kept_units_and_a_failed_stop_is_reported() {
        let listing: Vec<String> = [
            "spira-sentinel-prod.service loaded active running -",
            "spira-landing.service loaded active running -",
            "spira-loom-prod.service loaded active running -",
            "spira-runtime-prod.service loaded active running -",
            "spira-ops-prod.service loaded active running -",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let work: std::collections::BTreeSet<Plane> = [Plane::Work].into();
        let plane = |u: &str| {
            if u.contains("ops") {
                Plane::Maintenance
            } else {
                Plane::Work
            }
        };
        let units = stoppable_work_units(&listing, "-prod", &work, plane);
        assert_eq!(
            units,
            vec!["spira-sentinel-prod.service", "spira-landing.service"]
        );

        let mut tried = Vec::new();
        let failed = stop_all(&units, |u| {
            tried.push(u.to_string());
            u != "spira-landing.service"
        });
        assert_eq!(tried, units, "one failed stop must not skip the rest");
        assert_eq!(failed, vec!["spira-landing.service"]);
        assert!(stop_all(&units, |_| true).is_empty());
    }

    #[test_id(to0137s)]
    #[test]
    fn a_start_waits_for_a_starting_service_and_names_each_one_not_active() {
        let units: Vec<String> = ["up", "slow", "looping"].map(String::from).to_vec();
        let reads = std::cell::Cell::new(0);
        let state = |u: &str| {
            let done = reads.get() > 1;
            let lines: &[&str] = match u {
                "up" => &["ActiveState=active", "SubState=running"],
                "slow" if done => &["ActiveState=active", "SubState=running"],
                "slow" => &["ActiveState=inactive", "SubState=dead", "Job=7"],
                _ => &[
                    "ActiveState=activating",
                    "SubState=auto-restart",
                    "Result=exit-code",
                ],
            };
            ServiceState::parse(&lines.iter().map(|l| l.to_string()).collect::<Vec<_>>())
        };
        let looping = "looping is not active (activating/auto-restart, Result=exit-code); check: systemctl --user status looping";
        let pause = || {
            reads.set(reads.get() + 1);
            true
        };
        assert_eq!(not_active(&units, state, pause), vec![looping]);
        assert_eq!(reads.get(), 2);

        reads.set(0);
        let out_of_time = || {
            reads.set(1);
            false
        };
        assert_eq!(
            not_active(&units, state, out_of_time),
            vec![
                "slow is still starting; check: systemctl --user status slow",
                looping
            ]
        );
    }

    #[test_id(t6gsuzv)]
    #[test]
    fn plane_is_none_when_undeclared_or_unknown() {
        assert_eq!(plane_from_unit_text("[Unit]\nDescription=x\n"), None);
        assert_eq!(plane_from_unit_text("[X-Spira]\nPlane=bogus\n"), None);
        assert_eq!(plane_from_unit_text(""), None);
    }
}
