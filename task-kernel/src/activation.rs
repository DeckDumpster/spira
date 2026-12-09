//! The release machine's activations and the maintenance freeze, as a watcher words them.

use crate::time::iso8601;

/// The newest `Activated` entry among the release machine records under `run_dir`, epoch seconds.
pub fn last_activation(run_dir: &std::path::Path) -> Option<u64> {
    last_activation_in(&release::machine::all(&run_dir.join("release")).ok()?)
}

/// [`last_activation`] over release records already read.
pub fn last_activation_in(releases: &[release::machine::Release]) -> Option<u64> {
    releases
        .iter()
        .flat_map(|r| r.events.iter())
        .filter(|e| e.to == release::machine::ReleaseState::Activated)
        .map(|e| e.at)
        .max()
}

/// A release activation whose store restart may still be under way.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Activation {
    pub sha: String,
    pub since: u64,
}

/// The newest release record whose newest entry is `Published` or `Activated`, when that entry is at most `bound_s` before `now`.
pub fn activation_window(run_dir: &std::path::Path, now: u64, bound_s: u64) -> Option<Activation> {
    activation_window_in(
        &release::machine::all(&run_dir.join("release")).ok()?,
        now,
        bound_s,
    )
}

/// [`activation_window`] over release records already read.
pub fn activation_window_in(
    releases: &[release::machine::Release],
    now: u64,
    bound_s: u64,
) -> Option<Activation> {
    use release::machine::ReleaseState::{Activated, Published};
    let (sha, last) = releases
        .iter()
        .filter_map(|r| r.events.last().map(|e| (&r.sha, e)))
        .filter(|(_, e)| matches!(e.to, Published | Activated))
        .max_by_key(|(_, e)| e.at)?;
    (now.saturating_sub(last.at) <= bound_s).then(|| Activation {
        sha: sha.clone(),
        since: last.at,
    })
}

/// `activation_window` at the present, under the configured bound; `None` when the bound does not resolve.
pub fn current_activation(run_dir: &std::path::Path) -> Option<Activation> {
    current_activation_in(&release::machine::all(&run_dir.join("release")).ok()?)
}

/// [`current_activation`] over release records already read.
pub fn current_activation_in(releases: &[release::machine::Release]) -> Option<Activation> {
    let bound: u64 = spira_config::process::cfg_parse("SPIRA_ACTIVATION_STORE_BOUND").ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    activation_window_in(releases, now, bound)
}

/// The non-paging line a watcher logs for an unreadable store inside an activation's window.
pub fn restart_wait(a: &Activation, bound_s: u64, why: &str) -> String {
    format!(
        "WAIT BLIND: store restarting for activation of {} since {} (bound {bound_s}s): {why}",
        a.sha.chars().take(12).collect::<String>(),
        iso8601(a.since)
    )
}

/// The page for an unreadable store whose activation restart has outrun its bound.
pub fn restart_overrun(a: &Activation, bound_s: u64, why: &str) -> String {
    format!("P0 BLIND: the store restart for activation {} since {} outran its bound {bound_s}s ({why}), so landing stalls are not being checked", a.sha.chars().take(12).collect::<String>(), iso8601(a.since))
}

/// The line the transitions log keeps for an unreadable store held stopped by a live maintenance.
pub fn maintenance_wait(m: &spira_world::freeze::Maintenance) -> String {
    format!(
        "WAIT BLIND: store stopped for maintenance by {} since {}: {}",
        m.owner,
        iso8601(m.since),
        m.why
    )
}

/// The one page for a maintenance whose owning process is gone with the hold still on.
pub fn maintenance_orphaned(m: &spira_world::freeze::Maintenance) -> String {
    format!("P0 BLIND: store maintenance by {} since {} is orphaned (pid {} gone); run world thaw-store", m.owner, iso8601(m.since), m.pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use release::machine::{Release, ReleaseEvent, ReleaseState as S};

    fn rel(sha: &str, path: &[(S, u64)]) -> Release {
        Release {
            sha: sha.into(),
            events: path
                .iter()
                .map(|(to, at)| ReleaseEvent {
                    to: *to,
                    reason: String::new(),
                    at: *at,
                    restarted: vec![],
                })
                .collect(),
        }
    }

    fn maintenance() -> spira_world::freeze::Maintenance {
        spira_world::freeze::Maintenance {
            owner: "me".into(),
            why: "compacting".into(),
            since: 0,
            pid: 77,
        }
    }

    #[test_id(tv3nus5)]
    #[test]
    fn the_last_activation_is_the_newest_activated_entry_across_all_releases() {
        let rs = [
            rel(
                "a",
                &[(S::Cut, 1), (S::Activated, 100), (S::RolledBack, 900)],
            ),
            rel("b", &[(S::Cut, 2), (S::Activated, 300)]),
            rel("c", &[(S::Cut, 3), (S::Published, 999)]),
        ];
        assert_eq!(last_activation_in(&rs), Some(300));
    }

    #[test_id(t051rkh)]
    #[test]
    fn no_activated_entry_means_no_last_activation() {
        assert_eq!(last_activation_in(&[]), None);
        assert_eq!(
            last_activation_in(&[rel("a", &[(S::Cut, 1), (S::Published, 5)])]),
            None
        );
    }

    #[test_id(t4ax4py)]
    #[test]
    fn a_release_published_or_activated_within_the_bound_is_an_open_window() {
        for last in [S::Published, S::Activated] {
            let rs = [rel("abc", &[(S::Cut, 1), (last, 1000)])];
            assert_eq!(
                activation_window_in(&rs, 1060, 60),
                Some(Activation {
                    sha: "abc".into(),
                    since: 1000
                })
            );
        }
    }

    #[test_id(t1hfben)]
    #[test]
    fn the_window_closes_one_second_past_the_bound() {
        let rs = [rel("abc", &[(S::Activated, 1000)])];
        assert!(activation_window_in(&rs, 1060, 60).is_some());
        assert_eq!(activation_window_in(&rs, 1061, 60), None);
    }

    #[test_id(tyuy357)]
    #[test]
    fn a_clock_behind_the_entry_is_inside_the_window() {
        let rs = [rel("abc", &[(S::Activated, 1000)])];
        assert!(activation_window_in(&rs, 900, 0).is_some());
    }

    #[test_id(t5xz21p)]
    #[test]
    fn a_release_whose_newest_entry_is_not_published_or_activated_opens_no_window() {
        for last in [S::Cut, S::Accepted, S::RolledBack] {
            let rs = [rel("abc", &[(S::Activated, 1000), (last, 1010)])];
            assert_eq!(activation_window_in(&rs, 1011, 600), None, "{last:?}");
        }
        assert_eq!(activation_window_in(&[], 1, 600), None);
        assert_eq!(activation_window_in(&[rel("abc", &[])], 1, 600), None);
    }

    #[test_id(tis7bb8)]
    #[test]
    fn the_window_is_the_release_with_the_newest_such_entry() {
        let rs = [
            rel("old", &[(S::Activated, 1000)]),
            rel("new", &[(S::Published, 1040)]),
            rel("done", &[(S::Activated, 1050), (S::RolledBack, 1055)]),
        ];
        let w = activation_window_in(&rs, 1045, 600).unwrap();
        assert_eq!((w.sha.as_str(), w.since), ("new", 1040));
    }

    #[test_id(tdtx9yf)]
    #[test]
    fn the_wait_line_names_twelve_characters_of_the_sha_the_time_the_bound_and_why() {
        let a = Activation {
            sha: "0123456789abcdef".into(),
            since: 0,
        };
        assert_eq!(
            restart_wait(&a, 120, "connection refused"),
            "WAIT BLIND: store restarting for activation of 0123456789ab since 1970-01-01T00:00:00Z (bound 120s): connection refused"
        );
    }

    #[test_id(twvpfp4)]
    #[test]
    fn the_overrun_page_is_the_blind_page_naming_the_activation_and_the_bound() {
        let a = Activation {
            sha: "short".into(),
            since: 86_400,
        };
        let line = restart_overrun(&a, 120, "timed out");
        assert!(line.starts_with("P0 BLIND: "));
        assert!(line.contains("activation short since 1970-01-02T00:00:00Z"));
        assert!(line.contains("outran its bound 120s (timed out)"));
    }

    #[test_id(t48da36)]
    #[test]
    fn the_wait_and_overrun_lines_differ_so_only_one_of_them_pages() {
        let a = Activation::default();
        assert!(!restart_wait(&a, 1, "x").starts_with("P0"));
        assert!(restart_overrun(&a, 1, "x").starts_with("P0"));
    }

    #[test_id(tmn9ud5)]
    #[test]
    fn a_live_maintenance_is_a_wait_line_and_an_orphaned_one_is_a_page_naming_the_pid() {
        let m = maintenance();
        assert_eq!(
            maintenance_wait(&m),
            "WAIT BLIND: store stopped for maintenance by me since 1970-01-01T00:00:00Z: compacting"
        );
        let page = maintenance_orphaned(&m);
        assert!(page.starts_with("P0 BLIND: "));
        assert!(page.contains("by me since 1970-01-01T00:00:00Z is orphaned (pid 77 gone)"));
        assert!(page.ends_with("run world thaw-store"));
    }
}
