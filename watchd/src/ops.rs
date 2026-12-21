//! Everything `watchd` asks systemd, `mail` or `/proc` to do, behind one trait so the
//! command logic (`cmd_status`, `cmd_restart`, …) is unit tested with a Fake
//! rather than a real systemd user manager or mailbox. `Real` is the production
//! implementation; DESIGN.md "Test strategy".

use spira_config::bounded::Counted as _;
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::Arc;

use runtime::units::{UnitHandle, Units};

pub trait Ops {
    /// The manager's `ActiveState` word for each unit, in the same order; `"?"` when the
    /// answer could not be had at all (no systemd, box has no user manager).
    fn is_active(&self, units: &[String]) -> Vec<String>;

    /// `(ActiveState, NRestarts)` keyed by unit name so a unit that has gone cannot shift the
    /// answers onto its neighbour; a unit the manager cannot be asked about is left out.
    fn show(&self, units: &[String]) -> HashMap<String, (String, String)>;

    /// `spira_unit` (conf.sh): the instance-qualified unit name if systemd knows it, else
    /// the plain form if THAT is known, else `"?"`.
    fn spira_unit(&self, base: &str, kind: &str, instance: &str) -> String;

    /// A process whose first three cmdline args include `target` (its first word) and
    /// which holds an exclusive flock on one of its own open files — `"pid <pid> holds
    /// <path>"`, or `None`.
    fn orphan_lock(&self, target: &str) -> Option<String>;
}

pub struct Real {
    pub systemctl: String,
    pub units: Arc<dyn Units>,
}

impl Real {
    pub fn new(systemctl: String, systemctl_override: Option<&str>) -> Real {
        Real {
            systemctl,
            units: runtime::units::host(systemctl_override),
        }
    }
}

// FORK-EDGE: `spira_unit` asks `is-enabled`, which Units does not serve; other reads go through `Real::units`.
fn systemctl_cmd(systemctl: &str) -> Command {
    let mut c = Command::new(systemctl);
    c.arg("--user");
    c
}

impl Ops for Real {
    fn is_active(&self, units: &[String]) -> Vec<String> {
        units
            .iter()
            .map(|u| {
                self.units.detail(&UnitHandle::named(u)).map_or_else(
                    |_| "?".to_string(),
                    |d| d.active_state.unwrap_or_else(|| "inactive".into()),
                )
            })
            .collect()
    }

    fn show(&self, units: &[String]) -> HashMap<String, (String, String)> {
        units
            .iter()
            .filter_map(|u| {
                let d = self.units.detail(&UnitHandle::named(u)).ok()?;
                Some((
                    u.clone(),
                    (
                        d.active_state.unwrap_or_else(|| "inactive".into()),
                        d.n_restarts.unwrap_or(0).to_string(),
                    ),
                ))
            })
            .collect()
    }

    fn spira_unit(&self, base: &str, kind: &str, instance: &str) -> String {
        let inst = if instance.is_empty() {
            format!("spira-{base}.{kind}")
        } else {
            format!("spira-{base}-{instance}.{kind}")
        };
        let plain = format!("spira-{base}.{kind}");
        let known = |unit: &str| -> bool {
            let ok = |sub: &str| {
                systemctl_cmd(&self.systemctl)
                    .arg(sub)
                    .arg(unit)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .counted()
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false)
            };
            ok("is-enabled") || ok("is-active")
        };
        if known(&inst) {
            inst
        } else if known(&plain) {
            plain
        } else {
            "?".to_string()
        }
    }

    fn orphan_lock(&self, target: &str) -> Option<String> {
        // `target` is the manifest row's whole target — "<program> <args...>" — but the
        // cmdline match below (like the /proc scan) is against the PROGRAM alone, never
        // the row's full string with its arguments still attached. Scar: passing `target`
        // whole here meant no live orphan ever matched, because /proc/<pid>/cmdline's argv
        // is NUL-separated (argv[0] is the program, argv[1] a separate element) and never
        // reassembles into "program args" as one space-joined string.
        let prog = target.split(' ').next().unwrap_or("");
        if prog.is_empty() {
            return None;
        }
        std::path::Path::new(prog).file_name()?.to_str()?;
        for pid in pids_with_arg(
            std::path::Path::new(system_paths::PROC),
            prog,
            std::process::id() as i32,
        ) {
            let fd_dir = format!("{}/{pid}/fd", system_paths::PROC);
            let Ok(entries) = std::fs::read_dir(&fd_dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(link) = std::fs::read_link(entry.path()) else {
                    continue;
                };
                if !link.is_absolute() || !link.is_file() {
                    continue;
                }
                if is_locked_by_someone(&link) {
                    return Some(format!("pid {pid} holds {}", link.display()));
                }
            }
        }
        None
    }
}

/// Every pid under `proc_root` (but `except`) whose first three argv elements include `prog`,
/// ascending — `/proc` read directly, never a `pgrep` child.
pub fn pids_with_arg(proc_root: &std::path::Path, prog: &str, except: i32) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut pids: Vec<i32> = entries
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<i32>().ok())
        .filter(|&pid| pid != except && cmdline_has_arg(proc_root, pid, prog))
        .collect();
    pids.sort_unstable();
    pids
}

fn cmdline_has_arg(proc_root: &std::path::Path, pid: i32, target: &str) -> bool {
    let Ok(raw) = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")) else {
        return false;
    };
    raw.split(|&b| b == 0).take(3).any(|arg| {
        std::str::from_utf8(arg)
            .map(|s| s == target)
            .unwrap_or(false)
    })
}

/// True when opening `path` and attempting a non-blocking exclusive flock FAILS — i.e.
/// somebody else already holds it. The attempt itself takes and immediately releases the
/// lock (dropping the `File` closes it) when it succeeds, so this never disturbs a lock
/// nobody holds.
fn is_locked_by_someone(path: &std::path::Path) -> bool {
    use std::os::unix::io::AsRawFd;
    let Ok(f) = std::fs::OpenOptions::new().append(true).open(path) else {
        return false;
    };
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    rc != 0
}

#[cfg(test)]
pub mod fake {
    use super::*;

    #[derive(Default)]
    pub struct Fake {
        pub active: HashMap<String, String>,
        pub shown: HashMap<String, (String, String)>,
        pub units: HashMap<(String, String), String>,
        pub orphans: HashMap<String, String>,
    }

    impl Ops for Fake {
        fn is_active(&self, units: &[String]) -> Vec<String> {
            units
                .iter()
                .map(|u| {
                    self.active
                        .get(u)
                        .cloned()
                        .unwrap_or_else(|| "?".to_string())
                })
                .collect()
        }
        fn show(&self, units: &[String]) -> HashMap<String, (String, String)> {
            units
                .iter()
                .filter_map(|u| self.shown.get(u).cloned().map(|v| (u.clone(), v)))
                .collect()
        }
        fn spira_unit(&self, base: &str, kind: &str, _instance: &str) -> String {
            self.units
                .get(&(base.to_string(), kind.to_string()))
                .cloned()
                .unwrap_or_else(|| "?".to_string())
        }
        fn orphan_lock(&self, target: &str) -> Option<String> {
            self.orphans.get(target).cloned()
        }
    }
}

#[cfg(test)]
mod real_tests {
    use super::*;

    #[test_id(t2xxdls)]
    #[test]
    fn pids_with_arg_reads_proc_argv_exactly_and_skips_the_excluded_pid() {
        let tmp = testkit::TempDir::new("watchd-proc");
        let root = tmp.path().to_path_buf();
        for (pid, argv) in [
            ("10", &b"usr/bin/foo\0--x\0"[..]),
            ("11", b"bash\0usr/bin/foo\0"),
            ("12", b"usr/bin/foobar\0"),
            ("13", b"usr/bin/foo\0"),
            ("self", b"usr/bin/foo\0"),
        ] {
            std::fs::create_dir_all(root.join(pid)).unwrap();
            std::fs::write(root.join(pid).join("cmdline"), argv).unwrap();
        }
        assert_eq!(pids_with_arg(&root, "usr/bin/foo", 13), vec![10, 11]);
    }

    fn real_over(u: runtime::units::ScriptedUnits) -> Real {
        Real {
            systemctl: "nonexistent/systemctl".into(),
            units: Arc::new(u),
        }
    }

    fn scripted() -> runtime::units::ScriptedUnits {
        runtime::units::ScriptedUnits::new(Arc::new(runtime::ports::VirtualClock::new(0)))
    }

    fn installed(name: &str, active: &str, restarts: u32) -> runtime::units::UnitDetail {
        runtime::units::UnitDetail {
            active_state: Some(active.into()),
            n_restarts: Some(restarts),
            load_state: Some("loaded".into()),
            state: runtime::units::state_of_word(active),
            ..runtime::units::UnitDetail::absent(name)
        }
    }

    #[test_id(tgpdueo)]
    #[test]
    fn is_active_reads_each_units_state_from_the_port_in_order() {
        let u = scripted();
        u.install_detail(installed("a.service", "active", 0));
        u.install_detail(installed("b.service", "failed", 2));
        let r = real_over(u);
        assert_eq!(
            r.is_active(&[
                "b.service".into(),
                "a.service".into(),
                "gone.service".into()
            ]),
            ["failed", "active", "inactive"]
        );
    }

    #[test_id(tcezzu0)]
    #[test]
    fn show_keys_state_and_restarts_by_unit_name() {
        let u = scripted();
        u.install_detail(installed("a.service", "active", 3));
        let m = real_over(u).show(&["a.service".into()]);
        assert_eq!(
            m.get("a.service"),
            Some(&("active".to_string(), "3".to_string()))
        );
    }

    #[test_id(txfqpy3)]
    #[test]
    fn an_unreachable_manager_reads_as_unknown_not_inactive() {
        let r = Real {
            systemctl: "x".into(),
            units: runtime::units::unreachable("down"),
        };
        assert_eq!(r.is_active(&["a.service".into()]), ["?"]);
        assert!(r.show(&["a.service".into()]).is_empty());
    }

    #[test_id(t3hw5ch)]
    #[test]
    fn a_systemctl_override_decides_what_status_reads_instead_of_the_live_manager() {
        let tmp = testkit::TempDir::new("watchd-stub");
        let stub = tmp.path().join("stubctl");
        testkit::write_exe(&stub, "#!/bin/sh\nprintf 'Id=spira-a-prod.service\\nLoadState=loaded\\nActiveState=failed\\nNRestarts=7\\n'\n");
        let r = Real::new(
            stub.to_string_lossy().into_owned(),
            Some(&stub.to_string_lossy()),
        );
        assert_eq!(r.is_active(&["spira-a-prod.service".into()]), ["failed"]);
        assert_eq!(
            r.show(&["spira-a-prod.service".into()])
                .get("spira-a-prod.service"),
            Some(&("failed".to_string(), "7".to_string()))
        );
    }
}
