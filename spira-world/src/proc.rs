//! /proc scanning — world.sh's `argv_has`, `live_dwarves`, `live_workers`, and the
//! `work_services` exclusion, all NEVER `pgrep -f` (law-pgrep-nominates: a substring match
//! against the whole command line nominates any shell whose `-c` text merely mentions the
//! path, including this process's own). Every predicate here matches an EXACT argv element,
//! read from `/proc/<pid>/cmdline`, which is NUL-separated and therefore immune to the
//! quoting tricks a substring match falls for.

/// `argv_has` — true when one of `wants` is an exact element of `cmdline` (a raw
/// `/proc/<pid>/cmdline` buffer: NUL-separated, NUL-terminated). Pure and fast: no I/O, so
/// every caller below can be tested without a real `/proc`.
pub fn argv_has(cmdline: &[u8], wants: &[&str]) -> bool {
    cmdline
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .any(|tok| wants.iter().any(|w| tok == w.as_bytes()))
}

/// The pids in `table` whose argv contains one of `worker_paths` (gate.sh / landing-pass, both
/// homes) — the processes that survive a `spira-landing.service` stop if it was killed before
/// they finished.
pub fn live_workers(table: &[(u32, Vec<u8>)], worker_paths: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = table
        .iter()
        .filter(|(_, cmdline)| argv_has(cmdline, worker_paths))
        .map(|(pid, _)| pid.to_string())
        .collect();
    out.sort();
    out
}

/// Is `unit` one of the work services `world.sh stop` excludes deliberately: the query
/// engine behind the operator's dashboard (`spira-loom[-<instance>]`). Pure string matching.
pub fn is_excluded_work_service(unit: &str, instance_suffix: &str) -> bool {
    unit == "spira-loom.service" || unit == format!("spira-loom{instance_suffix}.service")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmdline(parts: &[&str]) -> Vec<u8> {
        let mut v = Vec::new();
        for p in parts {
            v.extend_from_slice(p.as_bytes());
            v.push(0);
        }
        v
    }

    #[test_id(tw7vi50)]
    #[test]
    fn argv_has_matches_exact_element_only() {
        let c = cmdline(&["bash", "-c", "echo /opt/x/spira/dwarf.sh"]);
        // The path only appears inside a -c STRING, never as its own argv element.
        assert!(!argv_has(&c, &["opt/x/spira/dwarf.sh"]));
        let c2 = cmdline(&["opt/x/spira/dwarf.sh", "--bead", "sp-1"]);
        assert!(argv_has(&c2, &["opt/x/spira/dwarf.sh"]));
    }

    #[test_id(t4fwb4d)]
    #[test]
    fn argv_has_is_immune_to_operator_discussing_the_path() {
        // The scar world.sh's own comment names: a shell whose -c text merely mentions the
        // path must not be nominated.
        let c = cmdline(&["bash", "-c", "cat $SPIRA_PROD/dwarf.sh"]);
        assert!(!argv_has(&c, &["prod/dwarf.sh"]));
    }

    #[test_id(tjmtuqp)]
    #[test]
    fn live_workers_finds_gate_and_landing_pass() {
        let table = [
            (
                55,
                cmdline(&["opt/x/spira/gate.sh", "concierge/sp-1", "spira"]),
            ),
            (56, cmdline(&["bash", "-c", "opt/x/bin/landing-pass x"])),
        ];
        let found = live_workers(&table, &["opt/x/spira/gate.sh", "opt/x/bin/landing-pass"]);
        assert_eq!(found, vec!["55".to_string()]);
    }

    #[test_id(tu0fwyt)]
    #[test]
    fn excluded_work_services_cover_loom_of_this_instance() {
        assert!(is_excluded_work_service("spira-loom-prod.service", "-prod"));
        assert!(!is_excluded_work_service("spira-landing.service", "-prod"));
        assert!(
            !is_excluded_work_service("spira-loom-prod.service", ""),
            "wrong instance suffix must not match"
        );
    }
}

/// `kill -<sig> <pid>` without a `kill` child: `pid` as a pidfile holds it. Anything that is not
/// a single process id above 1 is refused, never widened to a process group.
pub fn signal(pid: &str, sig: i32) -> bool {
    match pid.trim().parse::<libc::pid_t>() {
        // SAFETY: kill(2) on one positive pid; no memory is passed.
        Ok(p) if p > 1 => unsafe { libc::kill(p, sig) == 0 },
        _ => false,
    }
}

#[cfg(test)]
mod signal_tests {
    use super::*;

    #[test_id(tm8z9ik)]
    #[test]
    fn signal_reaches_a_live_child_and_refuses_groups_and_junk() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert!(signal(&format!("{}\n", child.id()), libc::SIGTERM));
        let status = child.wait().unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(libc::SIGTERM));
        for junk in ["", "0", "-1", "1", "abc", "12 13"] {
            assert!(!signal(junk, 0), "{junk:?}");
        }
    }
}
