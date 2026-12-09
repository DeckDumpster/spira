//! The sweeps task group: `hel.sweep`, `hel.reap_stale`, `hel.reap_terminal`, `lc.ship`,
//! `mail.tidy`, the round-VM section, `sweep.archive`, `sweep.reclaim` and `sweep.tsd`.
//! Each module runs on `task_kernel::kit`; a host lists the rows through [`Sweeps::TASKS`],
//! naming its own settings and effects.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use std::marker::PhantomData;

use task_kernel::kit::{build, cadence_ms};
use task_kernel::topics::{HEARS_WORLD, LAND_REF_TOPICS, SPIRA_BRANCH_TOPICS};
use task_kernel::{Reads, Settings, Task};

pub mod hel_reap_stale;
pub mod hel_reap_terminal;
pub mod hel_sweep;
pub mod lc_ship;
pub mod mail_tidy;
pub mod roundvm_section;
pub mod sweep_archive;
pub mod sweep_reclaim;
pub mod sweep_tsd;
pub mod world;

use hel_reap_stale::HelReapStale;
use hel_reap_terminal::HelReapTerminal;
use hel_sweep::HelSweep;
use lc_ship::LcShip;
use mail_tidy::MailTidy;
use roundvm_section::RoundvmSection;
use sweep_archive::SweepArchive;
use sweep_reclaim::SweepReclaim;
use sweep_tsd::SweepTsd;

/// What the sweeps ask of the host's effects.
pub trait Host: 'static {
    fn run_dir(&self) -> &std::path::Path;
    /// The store's socket.
    fn lc_socket(&self) -> &std::path::Path;
    fn repos(&self) -> Vec<sweep_reclaim::Repo>;
    fn refs(&self) -> &spira_pub::refs::RefBus;
    fn units(&self) -> Option<&dyn runtime::units::Units>;
    fn metrics_endpoint(&self) -> Option<&str>;
    /// The registry of repositories under `home`, built again only when what it reads moved.
    fn held_registry(
        &self,
        run: &std::path::Path,
        home: &std::path::Path,
    ) -> spira_config::repos::Registry;
}

/// The class each of this group's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("hel.reap_stale.destroy_worktree", Git),
        ("hel.reap_stale.observe", Store),
        ("hel.reap_stale.prune", Git),
        ("hel.reap_terminal.destroy_worktree", Git),
        ("hel.reap_terminal.observe", Store),
        ("hel.reap_terminal.prune", Git),
        ("hel.reap_terminal.remove_scratch", Host),
        ("hel.sweep.archive", Git),
        ("hel.sweep.close_on_land", Store),
        ("hel.sweep.content_on_base", Store),
        ("hel.sweep.free_worktree", Git),
        ("hel.sweep.observe", Store),
        ("hel.sweep.orphan_worktree", Git),
        ("hel.sweep.pr_tip", Forge),
        ("hel.sweep.prune", Git),
        ("hel.sweep.send", Git),
        ("mail.tidy.archive", Host),
        ("mail.tidy.observe", Store),
        ("lc.ship.observe", Host),
        ("lc.ship.drain", Host),
        ("lc.ship.drain_snapshot", Host),
        ("roundvm.section.observe", Host),
        ("roundvm.section.publish", Store),
        ("sweep.archive.index", Host),
        ("sweep.archive.observe", Host),
        ("sweep.archive.reclaim", Host),
        ("sweep.archive.store", Host),
        ("sweep.reclaim.maintain", Git),
        ("sweep.reclaim.observe", Store),
        ("sweep.reclaim.remove_tmp", Host),
        ("sweep.reclaim.trim_cache", Host),
        ("sweep.reclaim.cap_log", Host),
        ("sweep.tsd.observe", Host),
        ("sweep.tsd.prune", Host),
    ]
};

/// The sweeps' rows for a host whose settings are `S` and whose effects are `E`.
pub struct Sweeps<S, E>(PhantomData<(S, E)>);

impl<S: Settings + 'static, E: Host> Sweeps<S, E> {
    pub const TASKS: &'static [Task<S, E>] = &[
        Task {
            name: hel_sweep::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/", "readiness/", "deliveries/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: HelSweep::boot,
            cadence_ms: cadence_ms::<HelSweep, S>,
            files: hel_sweep::files,
            units: |_| vec![],
            forge: &[runtime::ForgeKind::PullRequest],
            topics: &[
                LAND_REF_TOPICS,
                SPIRA_BRANCH_TOPICS,
                spira_pub::topics::WORLD_STATE,
            ],
            period: None,
            effects: hel_sweep::EFFECTS,
            runners: &[
                (hel_sweep::OBSERVE, |e, _, s| {
                    hel_sweep::observe(
                        &sweep_world(e)?,
                        &lc(e),
                        e.refs(),
                        &hel_sweep::Pinned::read(&pinned)?,
                        &s.input,
                        store_view::shared().and_then(|v| v.claim_rev()),
                    )
                }),
                (hel_sweep::PR_TIP, |e, _, s| {
                    hel_sweep::pr_tip(&sweep_world(e)?, &s.input)
                }),
                (hel_sweep::SEND, |e, _, s| {
                    hel_sweep::send(
                        &sweep_world(e)?,
                        &lc(e),
                        e.units(),
                        &hel_sweep::Pinned::read(&pinned)?,
                        &pinned("SPIRA_RELEASE")?,
                        &s.input,
                    )
                }),
                (hel_sweep::CONTENT_ON_BASE, |e, _, s| {
                    hel_sweep::content_on_base(&sweep_world(e)?, &lc(e), &s.input)
                }),
                (hel_sweep::CLOSE_ON_LAND, |e, _, s| {
                    hel_sweep::close_on_land(&sweep_world(e)?, &lc(e), &s.input)
                }),
                (hel_sweep::ARCHIVE, |e, _, s| {
                    hel_sweep::archive(&sweep_world(e)?, &s.input)
                }),
                (hel_sweep::FREE_WORKTREE, |e, _, s| {
                    hel_sweep::destroy_worktree(
                        &sweep_world(e)?,
                        hel_sweep::FREE_WORKTREE,
                        &s.input,
                    )
                }),
                (hel_sweep::ORPHAN_WORKTREE, |e, _, s| {
                    hel_sweep::destroy_worktree(
                        &sweep_world(e)?,
                        hel_sweep::ORPHAN_WORKTREE,
                        &s.input,
                    )
                }),
                (hel_sweep::PRUNE, |e, _, s| {
                    hel_sweep::prune(&sweep_world(e)?, &s.input)
                }),
            ],
            keys: &[hel_sweep::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<HelSweep, S>,
        },
        Task {
            name: hel_reap_terminal::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/", "readiness/", "deliveries/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: HelReapTerminal::boot,
            cadence_ms: cadence_ms::<HelReapTerminal, S>,
            files: hel_reap_terminal::files,
            units: |_| vec![],
            forge: &[],
            topics: HEARS_WORLD,
            period: None,
            effects: hel_reap_terminal::EFFECTS,
            runners: &[
                (hel_reap_terminal::OBSERVE, |e, _, _| {
                    hel_reap_terminal::observe(&hel_world(e)?, &lc(e))
                }),
                (hel_reap_terminal::DESTROY_WORKTREE, |e, _, s| {
                    hel_reap_terminal::destroy(&hel_world(e)?, &s.input)
                }),
                (hel_reap_terminal::REMOVE_SCRATCH, |e, _, s| {
                    hel_reap_terminal::remove_scratch(&hel_world(e)?, &s.input)
                }),
                (hel_reap_terminal::PRUNE, |e, _, s| {
                    hel_reap_terminal::prune(&hel_world(e)?, &s.input)
                }),
            ],
            keys: &[hel_reap_terminal::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<HelReapTerminal, S>,
        },
        Task {
            name: hel_reap_stale::NAME,
            reads: Reads::Looks {
                wakes: &["lifecycle/", "planning/", "readiness/", "deliveries/"],
                looks: &["locks/lifecycle/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: HelReapStale::boot,
            cadence_ms: cadence_ms::<HelReapStale, S>,
            files: hel_reap_stale::files,
            units: |_| vec![],
            forge: &[],
            topics: &[LAND_REF_TOPICS, spira_pub::topics::WORLD_STATE],
            period: None,
            effects: hel_reap_stale::EFFECTS,
            runners: &[
                (hel_reap_stale::OBSERVE, |e, _, _| {
                    hel_reap_stale::observe(&hel_world(e)?, &lc(e))
                }),
                (hel_reap_stale::DESTROY_WORKTREE, |e, _, s| {
                    hel_reap_stale::destroy(&hel_world(e)?, &s.input)
                }),
                (hel_reap_stale::PRUNE, |e, _, _| {
                    hel_reap_stale::prune(&hel_world(e)?)
                }),
            ],
            keys: &[hel_reap_stale::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<HelReapStale, S>,
        },
        Task {
            name: roundvm_section::NAME,
            reads: Reads::Looks {
                wakes: &[],
                looks: &["telemetry/sections/"],
            },
            plane: runtime::Plane::Work,
            signal: &[],
            boot: RoundvmSection::boot,
            cadence_ms: |_| roundvm_section::CADENCE_MS,
            files: roundvm_section::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: roundvm_section::EFFECTS,
            runners: &[
                (roundvm_section::OBSERVE, |_, _, _| {
                    roundvm_section::observe(mail_tidy::wall_secs())
                }),
                (roundvm_section::PUBLISH, |e, _, _| {
                    roundvm_section::publish(lc(e), mail_tidy::wall_secs())
                }),
            ],
            keys: &[roundvm_section::KEYS],
            wake: task_kernel::wake::keep,
            build: |_| RoundvmSection::new().registration(),
        },
        Task {
            name: lc_ship::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: LcShip::boot,
            cadence_ms: cadence_ms::<LcShip, S>,
            files: lc_ship::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: lc_ship::EFFECTS,
            runners: &[
                (lc_ship::OBSERVE, |e, _, _| {
                    lc_ship::observe(
                        e.run_dir(),
                        &pinned(lc_ship::URL_KEY)?,
                        &pinned(lc_ship::DIR_KEY)?,
                    )
                }),
                (lc_ship::DRAIN, |_, _, s| {
                    lc_ship::drain(
                        &pinned(lc_ship::URL_KEY)?,
                        &s.input,
                        |k| std::env::var(k).ok(),
                        spira_config::process::cfg_parse("SPIRA_LC_BACKUP_PART_BYTES")?,
                    )
                }),
                (lc_ship::DRAIN_SNAPSHOT, |_, _, s| {
                    lc_ship::drain_snapshot(
                        &pinned(lc_ship::URL_KEY)?,
                        &s.input,
                        |k| std::env::var(k).ok(),
                        spira_config::process::cfg_parse("SPIRA_LC_BACKUP_PART_BYTES")?,
                    )
                }),
            ],
            keys: &[lc_ship::KEYS],
            wake: |_, w| runtime::Wake {
                arrivals: w.files.clone(),
                ..w
            },
            build: build::<LcShip, S>,
        },
        Task {
            name: sweep_reclaim::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: SweepReclaim::boot,
            cadence_ms: cadence_ms::<SweepReclaim, S>,
            files: sweep_reclaim::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: sweep_reclaim::EFFECTS,
            runners: &[
                (sweep_reclaim::OBSERVE, |e, _, _| {
                    sweep_reclaim::observe(
                        &sweep_reclaim::Pinned::read(&pinned)?,
                        sweep_reclaim::with_wiki(e.repos(), &pinned("SPIRA_WIKI")?),
                    )
                }),
                (sweep_reclaim::REMOVE_TMP, |_, _, s| {
                    sweep_reclaim::remove_tmp(&sweep_reclaim::Pinned::read(&pinned)?, &s.input)
                }),
                (sweep_reclaim::TRIM_CACHE, |_, _, s| {
                    sweep_reclaim::trim_cache(&sweep_reclaim::Pinned::read(&pinned)?, &s.input)
                }),
                (sweep_reclaim::CAP_LOG, |_, _, s| {
                    sweep_reclaim::cap_log(&sweep_reclaim::Pinned::read(&pinned)?, &s.input)
                }),
                (sweep_reclaim::MAINTAIN, |_, _, s| {
                    sweep_reclaim::maintain(&runtime::ports::SysProc, &s.input)
                }),
            ],
            keys: &[sweep_reclaim::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<SweepReclaim, S>,
        },
        Task {
            name: sweep_tsd::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: SweepTsd::boot,
            cadence_ms: cadence_ms::<SweepTsd, S>,
            files: sweep_tsd::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: sweep_tsd::EFFECTS,
            runners: &[
                (sweep_tsd::OBSERVE, |e, _, _| {
                    sweep_tsd::observe(
                        e.run_dir(),
                        &pinned(sweep_tsd::KEEP_DAYS_KEY)?,
                        &pinned(sweep_tsd::BY_FAMILY_KEY)?,
                    )
                }),
                (sweep_tsd::PRUNE, |e, _, s| {
                    sweep_tsd::prune(e.run_dir(), &s.input)
                }),
            ],
            keys: &[sweep_tsd::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<SweepTsd, S>,
        },
        Task {
            name: mail_tidy::NAME,
            reads: Reads::Only(&["planning/"]),
            plane: runtime::Plane::Work,
            signal: &[],
            boot: MailTidy::boot,
            cadence_ms: cadence_ms::<MailTidy, S>,
            files: mail_tidy::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: mail_tidy::EFFECTS,
            runners: &[
                (mail_tidy::OBSERVE, |e, _, s| {
                    serde_json::to_string(&mail_tidy::observe(
                        &lc(e),
                        &s.input,
                        mail_tidy::wall_secs(),
                    ))
                    .map_err(|e| e.to_string())
                }),
                (mail_tidy::ARCHIVE, |_, _, s| mail_tidy::archive(&s.input)),
            ],
            keys: &[mail_tidy::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<MailTidy, S>,
        },
        Task {
            name: sweep_archive::NAME,
            reads: Reads::None,
            plane: runtime::Plane::Work,
            signal: &[],
            boot: SweepArchive::boot,
            cadence_ms: cadence_ms::<SweepArchive, S>,
            files: sweep_archive::files,
            units: |_| vec![],
            forge: &[],
            topics: &[],
            period: None,
            effects: sweep_archive::EFFECTS,
            runners: &[
                (sweep_archive::OBSERVE, |_, _, _| {
                    sweep_archive::observe(&archive_paths()?)
                }),
                (sweep_archive::STORE, |e, _, s| {
                    sweep_archive::store(
                        &archive_paths()?,
                        &runtime::ports::SysProc,
                        &s.input,
                        e.metrics_endpoint(),
                    )
                }),
                (sweep_archive::INDEX, |e, _, _| {
                    sweep_archive::index(&archive_paths()?, e.metrics_endpoint())
                }),
                (sweep_archive::RECLAIM, |_, _, s| {
                    sweep_archive::reclaim(&archive_paths()?, &s.input)
                }),
            ],
            keys: &[sweep_archive::KEYS],
            wake: task_kernel::wake::keep,
            build: build::<SweepArchive, S>,
        },
    ];
}

/// `sweep.archive`'s paths from the pinned config; the home directory names the default
/// transcript directory the sweep does not refuse on.
fn archive_paths() -> Result<sweep_archive::archive::Paths, String> {
    sweep_archive::paths(
        &spira_config::process::cfg,
        &std::env::home_dir().unwrap_or_default(),
        &spira_config::process::spec()?,
    )
}

/// The hel world the hel tasks act through: this run, the pinned release, the store's socket.
pub fn hel_world(e: &impl Host) -> Result<hel::real::Real, String> {
    hel_reap_stale::world_with(e.run_dir(), &pinned("SPIRA_RELEASE")?, &lc(e), |home| {
        e.held_registry(e.run_dir(), home)
    })
}

/// The hel world `hel.sweep` acts through: [`hel_world`] with the pinned forge program.
pub fn sweep_world(e: &impl Host) -> Result<hel::real::Real, String> {
    hel_sweep::world(
        e.run_dir(),
        &pinned("SPIRA_RELEASE")?,
        &lc(e),
        &hel_sweep::Pinned::read(&pinned)?,
        |home| e.held_registry(e.run_dir(), home),
    )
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
        fn repos(&self) -> Vec<sweep_reclaim::Repo> {
            vec![]
        }
        fn refs(&self) -> &spira_pub::refs::RefBus {
            unreachable!("no row is run here")
        }
        fn units(&self) -> Option<&dyn runtime::units::Units> {
            None
        }
        fn metrics_endpoint(&self) -> Option<&str> {
            None
        }
        fn held_registry(&self, _: &Path, _: &Path) -> spira_config::repos::Registry {
            unreachable!("no row is run here")
        }
    }

    type Rows = Sweeps<Pins, Nowhere>;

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
