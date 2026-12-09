//! The sweeps task group: `hel.sweep`, `hel.reap_stale`, `hel.reap_terminal`, `lc.ship`,
//! `mail.tidy`, the round-VM section, `sweep.archive`, `sweep.reclaim` and `sweep.tsd`.
//! Each module runs on `task_kernel::kit`, is declared by its `task.toml`, and holds its own row,
//! its effect classes and what it needs of the host.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

pub mod world;
include!(concat!(env!("OUT_DIR"), "/task_modules.rs"));

/// What every sweep that reads the run directory, the store or the held registry asks of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    /// The registry of repositories under `home`, built again only when what it reads moved.
    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry;
}

/// The store client the runners reach lc-serve through: the host's socket, with the socket client's 5 s deadline.
pub fn lc(e: &impl Host) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket().to_path_buf())
}

/// A key's value from the process's pinned config, for a runner whose task reads it at the act.
pub fn pinned(key: &str) -> Result<String, String> {
    spira_config::process::cfg(key)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};

    use task_kernel::{Settings, Task};

    use super::*;

    struct Pins(BTreeMap<String, String>);

    impl Settings for Pins {
        fn task_config(&self) -> &BTreeMap<String, String> {
            &self.0
        }
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn queue_dir(&self) -> &Path {
            Path::new("queue")
        }
        fn repo_map(&self) -> &Path {
            Path::new("map-here")
        }
        fn wiki(&self) -> &Path {
            Path::new("wiki-here")
        }
        fn observing(&self, _: &str) -> bool {
            false
        }
    }

    struct Nowhere;

    impl Host for Nowhere {
        fn run_dir(&self) -> &Path {
            Path::new("run-here")
        }
        fn lc_socket(&self) -> &Path {
            Path::new("sock-here")
        }
        fn held_registry(&self, _: &Path, _: &Path) -> spira_config::repos::Registry {
            unreachable!("no row is run here")
        }
    }

    impl hel_sweep::Needs for Nowhere {
        fn refs(&self) -> &spira_pub::refs::RefBus {
            unreachable!("no row is run here")
        }
        fn units(&self) -> Option<&dyn runtime::units::Units> {
            None
        }
    }

    impl sweep_reclaim::Needs for Nowhere {
        fn repos(&self) -> Vec<sweep_reclaim::Repo> {
            vec![]
        }
    }

    impl sweep_archive::Needs for Nowhere {
        fn metrics_endpoint(&self) -> Option<&str> {
            None
        }
    }

    struct Rows;

    impl Rows {
        const TASKS: &'static [Task<Pins, Nowhere>] = &[
            hel_sweep::Row::<Pins, Nowhere>::TASK,
            hel_reap_terminal::Row::<Pins, Nowhere>::TASK,
            hel_reap_stale::Row::<Pins, Nowhere>::TASK,
            roundvm_section::Row::<Pins, Nowhere>::TASK,
            lc_ship::Row::<Pins, Nowhere>::TASK,
            sweep_reclaim::Row::<Pins, Nowhere>::TASK,
            sweep_tsd::Row::<Pins, Nowhere>::TASK,
            mail_tidy::Row::<Pins, Nowhere>::TASK,
            sweep_archive::Row::<Pins, Nowhere>::TASK,
        ];
    }

    fn pins(keys: &[&str], set: &[(&str, &str)]) -> Pins {
        Pins(
            keys.iter()
                .map(|k| {
                    let v = set.iter().find(|(n, _)| n == k).map_or("x", |(_, v)| *v);
                    (k.to_string(), v.to_string())
                })
                .collect(),
        )
    }

    #[test_id(t00pm3n)]
    #[test]
    fn the_rows_are_named_once_each_with_a_stream_of_their_own_and_a_runner_for_nothing_undeclared()
    {
        let names: BTreeSet<_> = Rows::TASKS.iter().map(|t| t.name).collect();
        let streams: BTreeSet<_> = Rows::TASKS.iter().map(|t| t.stream()).collect();
        assert_eq!(names.len(), Rows::TASKS.len());
        assert_eq!(streams.len(), Rows::TASKS.len());
        for t in Rows::TASKS {
            for (effect, _) in t.runners {
                assert!(
                    t.effects.contains(effect),
                    "{} runs {effect}, which it does not declare",
                    t.name
                );
            }
        }
    }

    #[test_id(tmz50pw)]
    #[test]
    fn a_rows_cadence_is_read_from_the_settings_it_is_handed_and_a_key_they_lack_refuses_the_build()
    {
        let row = Rows::TASKS
            .iter()
            .find(|t| t.name == hel_reap_stale::NAME)
            .unwrap();
        let keys = row.keys.concat();
        let s = pins(&keys, &[(hel_reap_stale::CADENCE_KEY, "4242")]);
        assert_eq!((row.cadence_ms)(&s), 4_242_000);
        let mut lacking = pins(&keys, &[]);
        lacking.0.remove(hel_reap_stale::CADENCE_KEY);
        assert!(std::panic::catch_unwind(|| (row.build)(&lacking)).is_err());
    }

    #[test_id(t0vj9np)]
    #[test]
    fn the_files_a_row_watches_follow_the_settings_run_directory() {
        let s = pins(&[], &[]);
        assert_eq!(
            hel_reap_terminal::files(&s),
            [Path::new("run-here/worktree").to_path_buf()]
        );
        assert_eq!(sweep_tsd::files(&s), [PathBuf::from("run-here/tsd")]);
    }

    #[test_id(tdbejpl)]
    #[test]
    fn a_family_is_due_a_second_past_its_retention_and_an_override_moves_it() {
        let day_ms = 86_400_000;
        let snap = |overrides: &[(&str, u32)]| sweep_tsd::Snapshot {
            families: vec![
                sweep_tsd::Family {
                    family: "a".into(),
                    bytes: 1,
                    oldest_ts: Some(1_000),
                },
                sweep_tsd::Family {
                    family: "b".into(),
                    bytes: 1,
                    oldest_ts: None,
                },
            ],
            default_days: 7,
            overrides: overrides.iter().map(|(f, d)| (f.to_string(), *d)).collect(),
        };
        assert_eq!(
            sweep_tsd::due(&snap(&[]), 0),
            Some(1_000 + 7 * day_ms + 1_000)
        );
        assert_eq!(
            sweep_tsd::due(&snap(&[("a", 2)]), 0),
            Some(1_000 + 2 * day_ms + 1_000)
        );
        assert_eq!(
            sweep_tsd::due(&snap(&[]), 1_000 + 7 * day_ms + 1_000),
            None,
            "a family already past its bound is not due again"
        );
    }

    fn quiet<T: task_kernel::kit::Stub>(set: &[(&str, &str)], idle: &impl serde::Serialize) {
        let idle = serde_json::to_string(idle).unwrap();
        task_kernel::kit::testing::t2_silent::<T>(set, &idle);
    }

    #[test_id(tv89js1)]
    #[test]
    fn an_idle_tick_asks_for_the_observe_and_nothing_else_and_journals_nothing() {
        quiet::<sweep_tsd::SweepTsd>(
            &[
                (sweep_tsd::CADENCE_KEY, "*-*-* 04:20:00"),
                (sweep_tsd::KEEP_DAYS_KEY, "30"),
                (sweep_tsd::BY_FAMILY_KEY, ""),
            ],
            &sweep_tsd::Snapshot::default(),
        );
        quiet::<hel_reap_stale::HelReapStale>(
            &[
                (hel_reap_stale::CADENCE_KEY, "3600"),
                (hel_reap_stale::IDLE_HOURS_KEY, "48"),
            ],
            &hel_reap_stale::Snapshot::default(),
        );
        quiet::<lc_ship::LcShip>(
            &[
                (lc_ship::CADENCE_KEY, "2"),
                (lc_ship::URL_KEY, "s3://off-box/lc/"),
                (lc_ship::DIR_KEY, ""),
            ],
            &lc_ship::Snapshot::default(),
        );
        quiet::<sweep_archive::SweepArchive>(
            &[(sweep_archive::CADENCE_KEY, "1200")],
            &sweep_archive::Snapshot::default(),
        );
    }
}
