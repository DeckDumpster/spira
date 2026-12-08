//! Family C, sweeps, of the scheduler consolidation design
//! (`wiki/projects/spira/designs/scheduler-consolidation-2026-11-03.md`). Its rows join the
//! service through `tasks::FAMILIES`.
//!
//! As in family B (`tasks::b`), each module under `c/` runs on `b::kit`.

use super::{Reads, Task};
use crate::tasks::b::kit::{build, cadence_ms};

pub mod asks_moot;
pub mod hel_reap_stale;
pub mod hel_reap_terminal;
pub mod hel_sweep;
pub mod lc_ship;
pub mod mail_tidy;
pub mod roundvm_section;
pub mod sweep_archive;
pub mod sweep_reclaim;
pub mod sweep_tsd;

use asks_moot::AsksMoot;
use hel_reap_stale::HelReapStale;
use hel_reap_terminal::HelReapTerminal;
use hel_sweep::HelSweep;
use lc_ship::LcShip;
use mail_tidy::MailTidy;
use roundvm_section::RoundvmSection;
use sweep_archive::SweepArchive;
use sweep_reclaim::SweepReclaim;
use sweep_tsd::SweepTsd;

pub static TASKS: &[Task] = &[
    Task {
        name: hel_sweep::NAME,
        reads: Reads::Looks {
            wakes: &["lifecycle/", "planning/", "readiness/", "deliveries/"],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: HelSweep::boot,
        cadence_ms: cadence_ms::<HelSweep>,
        files: hel_sweep::files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[
            super::LAND_REF_TOPICS,
            super::SPIRA_BRANCH_TOPICS,
            spira_pub::topics::WORLD_STATE,
        ],
        period: None,
        effects: hel_sweep::EFFECTS,
        runners: &[
            (hel_sweep::OBSERVE, |e, _, s| {
                hel_sweep::observe(
                    &sweep_world(e)?,
                    &crate::tasks::b::lc(e),
                    &e.refs,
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
                    &crate::tasks::b::lc(e),
                    e.units.as_deref(),
                    &hel_sweep::Pinned::read(&pinned)?,
                    &pinned("SPIRA_RELEASE")?,
                    &s.input,
                )
            }),
            (hel_sweep::CONTENT_ON_BASE, |e, _, s| {
                hel_sweep::content_on_base(&sweep_world(e)?, &crate::tasks::b::lc(e), &s.input)
            }),
            (hel_sweep::CLOSE_ON_LAND, |e, _, s| {
                hel_sweep::close_on_land(&sweep_world(e)?, &crate::tasks::b::lc(e), &s.input)
            }),
            (hel_sweep::ARCHIVE, |e, _, s| {
                hel_sweep::archive(&sweep_world(e)?, &s.input)
            }),
            (hel_sweep::FREE_WORKTREE, |e, _, s| {
                hel_sweep::destroy_worktree(&sweep_world(e)?, hel_sweep::FREE_WORKTREE, &s.input)
            }),
            (hel_sweep::ORPHAN_WORKTREE, |e, _, s| {
                hel_sweep::destroy_worktree(&sweep_world(e)?, hel_sweep::ORPHAN_WORKTREE, &s.input)
            }),
            (hel_sweep::PRUNE, |e, _, s| {
                hel_sweep::prune(&sweep_world(e)?, &s.input)
            }),
        ],
        keys: &[hel_sweep::KEYS],
        build: build::<HelSweep>,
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
        cadence_ms: cadence_ms::<HelReapTerminal>,
        files: hel_reap_terminal::files,
        units: |_| vec![],
        forge: &[],
        topics: super::HEARS_WORLD,
        period: None,
        effects: hel_reap_terminal::EFFECTS,
        runners: &[
            (hel_reap_terminal::OBSERVE, |e, _, _| {
                hel_reap_terminal::observe(&hel_world(e)?, &crate::tasks::b::lc(e))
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
        build: build::<HelReapTerminal>,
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
        cadence_ms: cadence_ms::<HelReapStale>,
        files: hel_reap_stale::files,
        units: |_| vec![],
        forge: &[],
        topics: &[super::LAND_REF_TOPICS, spira_pub::topics::WORLD_STATE],
        period: None,
        effects: hel_reap_stale::EFFECTS,
        runners: &[
            (hel_reap_stale::OBSERVE, |e, _, _| {
                hel_reap_stale::observe(&hel_world(e)?, &crate::tasks::b::lc(e))
            }),
            (hel_reap_stale::DESTROY_WORKTREE, |e, _, s| {
                hel_reap_stale::destroy(&hel_world(e)?, &s.input)
            }),
            (hel_reap_stale::PRUNE, |e, _, _| {
                hel_reap_stale::prune(&hel_world(e)?)
            }),
        ],
        keys: &[hel_reap_stale::KEYS],
        build: build::<HelReapStale>,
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
                roundvm_section::publish(crate::tasks::b::lc(e), mail_tidy::wall_secs())
            }),
        ],
        keys: &[roundvm_section::KEYS],
        build: |_| RoundvmSection::new().registration(),
    },
    Task {
        name: lc_ship::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: LcShip::boot,
        cadence_ms: cadence_ms::<LcShip>,
        files: lc_ship::files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: lc_ship::EFFECTS,
        runners: &[
            (lc_ship::OBSERVE, |e, _, _| {
                lc_ship::observe(
                    &e.world.run_dir,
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
        build: build::<LcShip>,
    },
    Task {
        name: sweep_reclaim::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SweepReclaim::boot,
        cadence_ms: cadence_ms::<SweepReclaim>,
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
                    sweep_reclaim::with_wiki(e.world.repos(), &pinned("SPIRA_WIKI")?),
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
        build: build::<SweepReclaim>,
    },
    Task {
        name: sweep_tsd::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SweepTsd::boot,
        cadence_ms: cadence_ms::<SweepTsd>,
        files: sweep_tsd::files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: sweep_tsd::EFFECTS,
        runners: &[
            (sweep_tsd::OBSERVE, |e, _, _| {
                sweep_tsd::observe(
                    &e.world.run_dir,
                    &pinned(sweep_tsd::KEEP_DAYS_KEY)?,
                    &pinned(sweep_tsd::BY_FAMILY_KEY)?,
                )
            }),
            (sweep_tsd::PRUNE, |e, _, s| {
                sweep_tsd::prune(&e.world.run_dir, &s.input)
            }),
        ],
        keys: &[sweep_tsd::KEYS],
        build: build::<SweepTsd>,
    },
    Task {
        name: mail_tidy::NAME,
        reads: Reads::Only(&["planning/"]),
        plane: runtime::Plane::Work,
        signal: &[],
        boot: MailTidy::boot,
        cadence_ms: cadence_ms::<MailTidy>,
        files: mail_tidy::files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: mail_tidy::EFFECTS,
        runners: &[
            (mail_tidy::OBSERVE, |e, _, s| {
                serde_json::to_string(&mail_tidy::observe(
                    &crate::tasks::b::lc(e),
                    &s.input,
                    mail_tidy::wall_secs(),
                ))
                .map_err(|e| e.to_string())
            }),
            (mail_tidy::ARCHIVE, |_, _, s| mail_tidy::archive(&s.input)),
        ],
        keys: &[mail_tidy::KEYS],
        build: build::<MailTidy>,
    },
    Task {
        name: asks_moot::NAME,
        reads: Reads::Looks {
            wakes: &["planning/"],
            looks: &["lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot: AsksMoot::boot,
        cadence_ms: cadence_ms::<AsksMoot>,
        files: |_| vec![],
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: asks_moot::EFFECTS,
        runners: &[
            (asks_moot::OBSERVE, |e, _, _| {
                asks_moot::observe(&crate::tasks::b::lc(e))
            }),
            (asks_moot::CHECK, |_, _, s| {
                asks_moot::check(&runtime::ports::SysProc, &s.input)
            }),
            (asks_moot::RESOLVE, |e, _, s| {
                asks_moot::resolve(&crate::tasks::b::lc(e), &s.input)
            }),
            (asks_moot::WITHDRAW, |e, _, s| {
                asks_moot::withdraw(&crate::tasks::b::lc(e), &s.input)
            }),
        ],
        keys: &[asks_moot::KEYS],
        build: build::<AsksMoot>,
    },
    Task {
        name: sweep_archive::NAME,
        reads: Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SweepArchive::boot,
        cadence_ms: cadence_ms::<SweepArchive>,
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
                sweep_archive::run_store(e, &archive_paths()?, &runtime::ports::SysProc, &s.input)
            }),
            (sweep_archive::INDEX, |e, _, _| {
                sweep_archive::run_index(e, &archive_paths()?)
            }),
            (sweep_archive::RECLAIM, |_, _, s| {
                sweep_archive::reclaim(&archive_paths()?, &s.input)
            }),
        ],
        keys: &[sweep_archive::KEYS],
        build: build::<SweepArchive>,
    },
];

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
pub fn hel_world(e: &crate::Effects) -> Result<hel::real::Real, String> {
    hel_reap_stale::world(
        &e.world.run_dir,
        &pinned("SPIRA_RELEASE")?,
        &crate::tasks::b::lc(e),
    )
}

/// The hel world `hel.sweep` acts through: [`hel_world`] with the pinned forge program.
pub fn sweep_world(e: &crate::Effects) -> Result<hel::real::Real, String> {
    hel_sweep::world(
        &e.world.run_dir,
        &pinned("SPIRA_RELEASE")?,
        &crate::tasks::b::lc(e),
        &hel_sweep::Pinned::read(&pinned)?,
    )
}

/// A key's value from the process's pinned config, for a runner whose task reads it at the act.
pub fn pinned(key: &str) -> Result<String, String> {
    spira_config::process::cfg(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use runtime::event::{StoreChanged, STORE_STREAM};
    use runtime::taskrig::TaskRig;

    const MINUTE_MS: u64 = 60_000;
    const HOUR_MS: u64 = 3_600_000;
    const DAY_MS: u64 = 86_400_000;

    fn row(name: &str) -> &'static Task {
        TASKS
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("{name} is not a family c row"))
    }

    fn rig_of(t: &Task, s: &Settings) -> TaskRig {
        TaskRig::new(1, crate::waking(t, s, (t.build)(s)))
            .unwrap()
            .with_sweep()
    }

    /// `rig` with every effect `t` declares answered empty, but the observe, which answers `answers` in turn and then its last one for good.
    fn answering(t: &Task, mut rig: TaskRig, answers: Vec<String>) -> TaskRig {
        for effect in t.effects {
            rig = rig.double(effect, |_| Ok(String::new()));
        }
        let asked = std::sync::atomic::AtomicUsize::new(0);
        rig.double(t.effects[0], move |_| {
            Ok(answers[asked
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                .min(answers.len() - 1)]
            .clone())
        })
    }

    fn boot(t: &Task, rig: &mut TaskRig) {
        let (_, stream, kind) = (t.boot)();
        rig.tick(stream, kind).unwrap();
    }

    fn asked(rig: &TaskRig, effect: &str) -> usize {
        rig.requested().iter().filter(|q| q.name == effect).count()
    }

    fn observes(t: &Task, rig: &TaskRig) -> usize {
        asked(rig, t.effects[0])
    }

    /// `name` booted at `now_ms` over the observe answers, with the effects `tweak` changes.
    fn booted_at(
        name: &str,
        now_ms: u64,
        answers: Vec<String>,
        tweak: impl FnOnce(TaskRig) -> TaskRig,
    ) -> (&'static Task, Settings, TaskRig) {
        let (t, s) = (row(name), crate::settings::fixture());
        let mut rig = tweak(answering(t, rig_of(t, &s), answers));
        rig.advance(now_ms).unwrap();
        boot(t, &mut rig);
        (t, s, rig)
    }

    /// The observe runs once more at `at` ms after boot, and not a millisecond before.
    fn assert_runs_at(t: &Task, rig: &mut TaskRig, at: u64) {
        let before = observes(t, rig);
        rig.advance(at - 1).unwrap();
        assert_eq!(observes(t, rig), before, "{}: ran before its due", t.name);
        rig.advance(1).unwrap();
        assert_eq!(
            observes(t, rig),
            before + 1,
            "{}: did not run at its due",
            t.name
        );
    }

    /// Nothing runs in the next `ms`: what armed the last run armed no other.
    fn assert_quiet_for(t: &Task, rig: &mut TaskRig, ms: u64) {
        let before = observes(t, rig);
        rig.advance(ms).unwrap();
        assert_eq!(
            observes(t, rig),
            before,
            "{}: ran again with nothing to arm it",
            t.name
        );
    }

    fn json(v: &impl serde::Serialize) -> String {
        serde_json::to_string(v).unwrap()
    }

    fn number(s: &Settings, key: &str) -> u64 {
        s.task_config[key]
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{key} is not a number in the fixture"))
    }

    #[test_id(tu1mpo3)]
    #[test]
    fn an_idle_hour_of_family_c_runs_none_of_its_observes() {
        let s = crate::settings::fixture();
        let reading = round_vm::section::Reading {
            passes: 3,
            infra_incomplete_share: 0.0,
            over_cap_share: 0.0,
            slots_in_use: vec![],
            oldest_leaves_in: None,
        };
        let named_dues: Vec<(&str, String, Vec<u64>)> = vec![(
            roundvm_section::NAME,
            json(&reading),
            (1..)
                .map(|k| k * roundvm_section::REFRESH_MS)
                .take_while(|at| *at <= HOUR_MS)
                .collect(),
        )];
        for t in TASKS {
            let (answer, dues) = named_dues
                .iter()
                .find(|(n, ..)| *n == t.name)
                .map_or((String::new(), vec![]), |(_, a, d)| (a.clone(), d.clone()));
            let mut rig = answering(t, rig_of(t, &s), vec![answer.clone()]);
            if t.name == roundvm_section::NAME {
                rig = rig.double(roundvm_section::PUBLISH, move |_| Ok(answer.clone()));
            }
            boot(t, &mut rig);
            assert!(
                observes(t, &rig) > 0,
                "{}: the boot asked for nothing, so the quiet below proves nothing",
                t.name
            );
            for _ in 0..61 {
                rig.advance(MINUTE_MS).unwrap();
            }
            let ran: Vec<u64> = rig
                .requested()
                .iter()
                .filter(|q| q.name == t.effects[0])
                .map(|q| q.at)
                .collect();
            let stated: Vec<u64> = std::iter::once(0).chain(dues).collect();
            assert_eq!(
                ran, stated,
                "{}: it ran in an idle hour at times its stated dues do not name",
                t.name
            );
        }
    }

    #[test_id(t5h229o)]
    #[test]
    fn every_declared_cause_of_a_family_c_row_wakes_it_once() {
        let s = crate::settings::fixture();
        let mut causes = 0;
        for t in TASKS {
            let mut rig = answering(t, rig_of(t, &s), vec![String::new()]);
            boot(t, &mut rig);
            let gap = (t.cadence_ms)(&s) + MINUTE_MS;
            for (rev, prefix) in (1..).zip(t.reads.prefixes()) {
                rig.advance(gap).unwrap();
                let before = observes(t, &rig);
                rig.deliver(
                    STORE_STREAM,
                    StoreChanged {
                        rev,
                        keys: vec![format!("{prefix}sp-x")],
                        reload: false,
                        ..Default::default()
                    }
                    .kind(),
                )
                .unwrap();
                rig.advance(MINUTE_MS).unwrap();
                assert_eq!(
                    observes(t, &rig),
                    before + 1,
                    "{}: a change under {prefix} did not wake it once",
                    t.name
                );
                causes += 1;
            }
            for file in (t.files)(&s) {
                rig.advance(gap).unwrap();
                let before = observes(t, &rig);
                rig.deliver_files(&[&file.to_string_lossy()]).unwrap();
                rig.advance(MINUTE_MS).unwrap();
                assert_eq!(
                    observes(t, &rig),
                    before + 1,
                    "{}: a change to {} did not wake it once",
                    t.name,
                    file.display()
                );
                causes += 1;
            }
            rig.advance(gap).unwrap();
            let before = observes(t, &rig);
            rig.deliver_files(&["nowhere/declared/by/no/row"]).unwrap();
            rig.advance(MINUTE_MS).unwrap();
            assert_eq!(
                observes(t, &rig),
                before,
                "{}: a file no row declared woke it",
                t.name
            );
        }
        assert!(
            causes >= TASKS.len(),
            "the rows declare too few causes ({causes}) for the check above to prove anything"
        );
    }

    #[test_id(togzegr)]
    #[test]
    fn sweep_tsd_arms_its_run_a_second_past_the_oldest_family_rows_keep_days_and_prunes_nothing_before(
    ) {
        let now = 10 * DAY_MS;
        let family = |name: &str, age_days: u64| sweep_tsd::Family {
            family: name.into(),
            bytes: 1,
            oldest_ts: Some(now - age_days * DAY_MS),
        };
        let snap = sweep_tsd::Snapshot {
            families: vec![family("fa", 3), family("fb", 5)],
            default_days: 7,
            overrides: Default::default(),
        };
        let (t, _, mut rig) = booted_at(sweep_tsd::NAME, now, vec![json(&snap)], |r| r);
        assert_eq!(
            asked(&rig, sweep_tsd::PRUNE),
            0,
            "nothing is past its keep days at boot"
        );
        let due = 2 * DAY_MS + 1_000;
        rig.advance(due - 1).unwrap();
        assert_eq!(
            (observes(t, &rig), asked(&rig, sweep_tsd::PRUNE)),
            (1, 0),
            "nothing runs before the older family's rows expire"
        );
        rig.advance(1).unwrap();
        assert_eq!(observes(t, &rig), 2);
        assert_eq!(
            asked(&rig, sweep_tsd::PRUNE),
            1,
            "only the five-day family is pruned, at its due"
        );
    }

    #[test_id(t8rae6h)]
    #[test]
    fn lc_ship_runs_when_a_file_is_renamed_into_its_queue_and_for_nothing_else() {
        let (t, s, mut rig) = booted_at(lc_ship::NAME, 0, vec![String::new()], |r| r);
        let queue = (t.files)(&s)
            .into_iter()
            .find(|p| p.ends_with("queue/revlog"))
            .expect("the revlog queue is declared");
        let before = observes(t, &rig);
        rig.advance(10 * MINUTE_MS).unwrap();
        rig.deliver_files(&[&queue.join("0001.rev").to_string_lossy()])
            .unwrap();
        rig.advance(MINUTE_MS).unwrap();
        assert_eq!(observes(t, &rig), before + 1);
        rig.advance(10 * MINUTE_MS).unwrap();
        rig.deliver_files(&[&queue
            .parent()
            .unwrap()
            .join("last-drain.json")
            .to_string_lossy()])
            .unwrap();
        rig.advance(MINUTE_MS).unwrap();
        assert_eq!(
            observes(t, &rig),
            before + 1,
            "a file beside the queues is no cause"
        );
    }

    fn queued() -> String {
        json(&lc_ship::Snapshot {
            dir: "d".into(),
            revlog: lc_ship::Queue {
                queued: 1,
                oldest: "a".into(),
            },
            ..Default::default()
        })
    }

    #[test_id(t136trn)]
    #[test]
    fn lc_ship_looks_again_a_cadence_after_an_in_flight_drain_passes_its_deadline() {
        let (t, s, mut rig) = booted_at(lc_ship::NAME, 0, vec![queued(), String::new()], |r| {
            r.hanging(lc_ship::DRAIN)
        });
        assert_eq!(asked(&rig, lc_ship::DRAIN), 1);
        assert_runs_at(t, &mut rig, 3_600_000 + (t.cadence_ms)(&s));
    }

    #[test_id(t0zizz7)]
    #[test]
    fn lc_ship_asks_again_a_cadence_after_a_failed_drain() {
        let (t, s, mut rig) = booted_at(lc_ship::NAME, 0, vec![queued(), String::new()], |r| {
            r.double(lc_ship::DRAIN, |_| Err("no route".into()))
        });
        assert_runs_at(t, &mut rig, (t.cadence_ms)(&s));
        assert_quiet_for(t, &mut rig, 3 * (t.cadence_ms)(&s));
    }

    #[test_id(tsooo47)]
    #[test]
    fn sweep_reclaim_arms_a_tmp_directory_for_the_moment_it_has_been_idle_long_enough() {
        let (t, s) = (row(sweep_reclaim::NAME), crate::settings::fixture());
        let idle_s = number(&s, sweep_reclaim::TMP_IDLE_KEY) * 3_600;
        let fresh = sweep_reclaim::Candidate {
            path: "tmp/a".into(),
            bytes: 1,
            age: idle_s - 90,
            verdict: sweep_reclaim::Verdict::Fresh,
        };
        let snap = sweep_reclaim::Snapshot {
            tmp: vec![fresh],
            ..Default::default()
        };
        let (_, _, mut rig) = booted_at(
            sweep_reclaim::NAME,
            0,
            vec![json(&snap), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, 90_000);
    }

    #[test_id(tdab2no)]
    #[test]
    fn sweep_reclaim_runs_its_size_checks_when_the_cache_dir_or_the_tmp_root_changes_at_its_top_level(
    ) {
        let dir = testkit::TempDir::new("reclaim-files");
        let (cache, tmp) = (dir.path().join("cache"), dir.path().join("tmp"));
        let mut s = crate::settings::fixture();
        s.task_config.insert(
            sweep_reclaim::CACHE_DIR_KEY.into(),
            cache.to_string_lossy().into(),
        );
        s.task_config.insert(
            sweep_reclaim::TMP_ROOT_KEY.into(),
            tmp.to_string_lossy().into(),
        );
        let t = row(sweep_reclaim::NAME);
        assert_eq!(
            (t.files)(&s),
            [
                vec![cache.clone(), tmp.clone()],
                crate::tasks::object_dirs(&s)
            ]
            .concat()
        );
        let mut rig = answering(t, rig_of(t, &s), vec![String::new()]);
        boot(t, &mut rig);
        for changed in [cache.join("ab"), tmp.join("scratch")] {
            rig.advance((t.cadence_ms)(&s) + MINUTE_MS).unwrap();
            let before = observes(t, &rig);
            rig.deliver_files(&[&changed.to_string_lossy()]).unwrap();
            rig.advance(MINUTE_MS).unwrap();
            assert_eq!(
                observes(t, &rig),
                before + 1,
                "a change at {} did not run the size checks",
                changed.display()
            );
        }
    }

    #[test_id(t6t86i9)]
    #[test]
    fn sweep_reclaim_asks_again_after_a_maintenance_that_found_the_lock_held() {
        let backlog = sweep_reclaim::Backlog {
            loose: 1_000,
            unindexed_packs: 0,
        };
        let snap = sweep_reclaim::Snapshot {
            repos: vec![sweep_reclaim::Repo {
                name: "r".into(),
                path: "r".into(),
                backlog: Some(backlog),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (t, _, mut rig) = booted_at(
            sweep_reclaim::NAME,
            0,
            vec![json(&snap), String::new()],
            |r| r.double(sweep_reclaim::MAINTAIN, |_| Err("held".into())),
        );
        assert_eq!(asked(&rig, sweep_reclaim::MAINTAIN), 1);
        assert_runs_at(t, &mut rig, 1_200_000);
    }

    #[test_id(th7fo3d)]
    #[test]
    fn mail_tidy_arms_an_unread_message_for_the_moment_it_stops_being_fresh() {
        let s = crate::settings::fixture();
        let fresh_s = number(&s, mail_tidy::FRESH_KEY);
        let now_s = 1_000_000;
        let msg = mail_tidy::Msg {
            path: "m/new/1".into(),
            mtime: now_s + 600 - fresh_s,
            subject: "s".into(),
            unread: true,
            ..Default::default()
        };
        let snap = mail_tidy::Snapshot {
            store_ok: true,
            messages: vec![msg],
            now: now_s,
            ..Default::default()
        };
        let (t, _, mut rig) =
            booted_at(mail_tidy::NAME, 0, vec![json(&snap), String::new()], |r| r);
        assert_runs_at(t, &mut rig, 600_000);
    }

    #[test_id(tfznzqp)]
    #[test]
    fn asks_moot_asks_again_a_cadence_after_a_check_while_a_predicate_is_open_and_not_otherwise() {
        let open = json(&asks_moot::Snapshot {
            asks: vec![asks_moot::Ask {
                id: "sp-a".into(),
                pred: "false".into(),
                works: vec![],
            }],
        });
        let (t, s, mut rig) = booted_at(
            asks_moot::NAME,
            0,
            vec![open, json(&asks_moot::Snapshot::default())],
            |r| r,
        );
        assert_runs_at(t, &mut rig, (t.cadence_ms)(&s));
        let before = observes(t, &rig);
        rig.advance(3 * (t.cadence_ms)(&s)).unwrap();
        assert_eq!(
            observes(t, &rig),
            before,
            "no ask is open, so nothing is asked again"
        );
    }

    #[test_id(tkl2d81)]
    #[test]
    fn sweep_archive_starts_the_rest_of_a_cut_pass_when_the_cut_one_ends() {
        use sweep_archive::{Row, Snapshot, Source};
        let sources: Vec<Source> = (0..sweep_archive::PASS_MAX + 1)
            .map(|i| Source {
                rel: format!("p/{i}.jsonl"),
                size: 1,
                mtime: 1,
            })
            .collect();
        let cut = Snapshot {
            sources: sources.clone(),
            projects_dir_exists: true,
            ..Default::default()
        };
        let done = Snapshot {
            index: sources
                .iter()
                .map(|s| {
                    (
                        s.rel.clone(),
                        Row {
                            bytes: 1,
                            mtime: 1,
                            body_exists: true,
                        },
                    )
                })
                .collect(),
            sources,
            projects_dir_exists: true,
            ..Default::default()
        };
        let (t, _, mut rig) =
            booted_at(sweep_archive::NAME, 0, vec![json(&cut), json(&done)], |r| {
                r.double(sweep_archive::STORE, |input| {
                    Ok(serde_json::from_str::<sweep_archive::Store>(input)
                        .unwrap()
                        .rel)
                })
            });
        assert_eq!(
            asked(&rig, sweep_archive::STORE),
            sweep_archive::PASS_MAX,
            "the pass named its cap"
        );
        assert_eq!(
            observes(t, &rig),
            1,
            "the rest of the pass waits for the index"
        );
        rig.advance(1).unwrap();
        assert_eq!(
            observes(t, &rig),
            2,
            "the observe that follows the cut pass's index ran at once"
        );
        assert_eq!(
            asked(&rig, sweep_archive::STORE),
            sweep_archive::PASS_MAX,
            "and found nothing left"
        );
    }

    #[test_id(tjbzb5z)]
    #[test]
    fn hel_sweep_runs_at_the_end_of_the_budget_of_a_pass_that_started() {
        let (t, s) = (row(hel_sweep::NAME), crate::settings::fixture());
        let orphan = hel_sweep::Orphan {
            id: "sp-o".into(),
            path: "p".into(),
            br: "b".into(),
        };
        let snap = hel_sweep::Snapshot {
            repo: "spira".into(),
            orphans: vec![orphan],
            ..Default::default()
        };
        let (_, _, mut rig) = booted_at(hel_sweep::NAME, 0, vec![json(&snap), "{}".into()], |r| {
            r.hanging(hel_sweep::ORPHAN_WORKTREE)
        });
        assert_runs_at(t, &mut rig, number(&s, hel_sweep::BUDGET_KEY) * 1000);
    }

    fn merged_world(merged: bool) -> String {
        let tip = "abc";
        let branch = hel_sweep::Branch {
            id: "sp-w".into(),
            br: "spira/sp-w".into(),
            tip: tip.into(),
            pr_merged_tip: merged.then(|| tip.to_string()),
            ..Default::default()
        };
        json(&hel_sweep::Snapshot {
            repo: "spira".into(),
            branches: vec![branch],
            rows: [("sp-w".to_string(), "SUBMITTED".to_string())].into(),
            ..Default::default()
        })
    }

    #[test_id(tvxiy8h)]
    #[test]
    fn a_virtual_day_with_a_submitted_branch_waiting_on_its_merge_makes_hel_sweep_read_nothing_more(
    ) {
        let (t, _, mut rig) = booted_at(hel_sweep::NAME, 0, vec![merged_world(false)], |r| r);
        assert_eq!(observes(t, &rig), 1);
        assert_quiet_for(t, &mut rig, 24 * HOUR_MS);
    }

    #[test_id(t82r93v)]
    #[test]
    fn a_pull_request_delivery_runs_hel_sweep_which_reaps_the_branch_the_forge_reports_merged_with_no_time_passing(
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};
        let (t, s) = (row(hel_sweep::NAME), crate::settings::fixture());
        let merged = std::sync::Arc::new(AtomicBool::new(false));
        let seen = merged.clone();
        let mut rig = t
            .effects
            .iter()
            .fold(rig_of(t, &s), |r, e| r.double(e, |_| Ok(String::new())))
            .double(hel_sweep::OBSERVE, move |_| {
                Ok(merged_world(seen.load(Ordering::SeqCst)))
            });
        boot(t, &mut rig);
        assert_eq!((observes(t, &rig), asked(&rig, hel_sweep::SEND)), (1, 0));
        rig.advance(24 * HOUR_MS).unwrap();
        assert_eq!(
            observes(t, &rig),
            1,
            "a day of the clock alone read nothing"
        );
        merged.store(true, Ordering::SeqCst);
        let before = rig.now();
        rig.deliver(
            runtime::FORGE_STREAM,
            runtime::ForgeChanged {
                repository: "acme/widgets".into(),
                kind: runtime::ForgeKind::PullRequest,
                number: Some(7),
            }
            .kind(),
        )
        .unwrap();
        assert_eq!(rig.now(), before, "no virtual time was advanced");
        assert_eq!(
            asked(&rig, hel_sweep::SEND),
            1,
            "the delivery woke the sweep, which sent the merged branch to be reaped"
        );
    }

    #[test_id(t3fyizl)]
    #[test]
    fn a_hel_sweep_pass_stopped_at_its_budget_finishes_the_branches_it_left_with_no_calendar_tick()
    {
        let s = crate::settings::fixture();
        let landed = hel_sweep::Branch {
            id: "sp-a".into(),
            br: "spira/sp-a".into(),
            tip: "abc".into(),
            content_on_base: true,
            merges_clean: true,
            ..Default::default()
        };
        let stuck = json(&hel_sweep::Snapshot {
            repo: "spira".into(),
            branches: vec![landed],
            rows: [("sp-a".to_string(), "SUBMITTED".to_string())].into(),
            ..Default::default()
        });
        let (_, _, mut rig) = booted_at(hel_sweep::NAME, 0, vec![stuck, merged_world(true)], |r| r);
        let sent = |rig: &TaskRig, id: &str| {
            rig.requested()
                .iter()
                .filter(|q| q.name == hel_sweep::SEND && q.input.contains(id))
                .count()
        };
        assert_eq!(
            (sent(&rig, "sp-a"), sent(&rig, "sp-w")),
            (1, 0),
            "the pass is held on its first leg, which never ends"
        );
        rig.advance(number(&s, hel_sweep::BUDGET_KEY) * 1000 + hel_sweep::MIN_GAP_MS)
            .unwrap();
        assert!(rig.now() < 35 * 60_000, "no calendar slot has come");
        assert_eq!(
            sent(&rig, "sp-w"),
            1,
            "the branches the budget left were sent"
        );
    }

    #[test_id(t1a1la1)]
    #[test]
    fn hel_reap_terminal_arms_a_rowless_entry_for_the_moment_it_passes_the_scratch_age() {
        let (t, s) = (row(hel_reap_terminal::NAME), crate::settings::fixture());
        let max_s = number(&s, "SPIRA_SCRATCH_MAX_AGE_HOURS") * 3_600;
        let entry = hel_reap_terminal::Entry {
            name: "scratch".into(),
            is_dir: true,
            age_secs: max_s - 120,
            ..Default::default()
        };
        let snap = hel_reap_terminal::Snapshot {
            rows_ok: true,
            entries: vec![entry],
            ..Default::default()
        };
        let (_, _, mut rig) = booted_at(
            hel_reap_terminal::NAME,
            0,
            vec![json(&snap), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, 120_000);
    }

    #[test_id(tt906bc)]
    #[test]
    fn hel_reap_terminal_looks_again_a_cadence_on_while_an_entry_is_held() {
        let (t, s) = (row(hel_reap_terminal::NAME), crate::settings::fixture());
        let entry = hel_reap_terminal::Entry {
            name: "mine".into(),
            is_dir: true,
            held: Some("keep marker".into()),
            ..Default::default()
        };
        let snap = hel_reap_terminal::Snapshot {
            rows_ok: true,
            rows: [("mine".to_string(), "WORKING".to_string())].into(),
            entries: vec![entry],
            ..Default::default()
        };
        let (_, _, mut rig) = booted_at(
            hel_reap_terminal::NAME,
            0,
            vec![json(&snap), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, (t.cadence_ms)(&s));
    }

    fn stale_snapshot(tree: hel_reap_stale::Worktree) -> String {
        json(&hel_reap_stale::Snapshot {
            halted: false,
            repos: vec![hel_reap_stale::Repo {
                name: "r".into(),
                root: "r".into(),
                landrefs: vec![],
                worktrees: vec![tree],
            }],
        })
    }

    #[test_id(twnfhsj)]
    #[test]
    fn hel_reap_stale_arms_a_tree_with_no_bead_for_four_hours_of_idleness_and_a_merged_one_for_one()
    {
        let s = crate::settings::fixture();
        assert!(
            number(&s, hel_reap_stale::IDLE_HOURS_KEY) > 4,
            "the fixture's idle window is longer than the unbeaded one"
        );
        let unbeaded = hel_reap_stale::Worktree {
            id: "sp-u".into(),
            path: "w/u".into(),
            idle_secs: 3_600,
            ..Default::default()
        };
        let (t, _, mut rig) = booted_at(
            hel_reap_stale::NAME,
            0,
            vec![stale_snapshot(unbeaded), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, 3 * 3_600_000);
        let merged = hel_reap_stale::Worktree {
            id: "sp-m".into(),
            path: "w/m".into(),
            bead_state: Some("WORKING".into()),
            branch: "spira/sp-m".into(),
            idle_secs: 600,
            ..Default::default()
        };
        let (t, _, mut rig) = booted_at(
            hel_reap_stale::NAME,
            0,
            vec![stale_snapshot(merged), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, 3_000_000);
    }

    #[test_id(t0edddx)]
    #[test]
    fn hel_reap_stale_looks_again_a_cadence_on_at_a_tree_a_holder_holds() {
        let (t, s) = (row(hel_reap_stale::NAME), crate::settings::fixture());
        let held = hel_reap_stale::Worktree {
            id: "sp-h".into(),
            path: "w/h".into(),
            holder: Some("pid 1".into()),
            bead_state: Some("WORKING".into()),
            ..Default::default()
        };
        let (_, _, mut rig) = booted_at(
            hel_reap_stale::NAME,
            0,
            vec![stale_snapshot(held), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, (t.cadence_ms)(&s));
        assert_quiet_for(t, &mut rig, 3 * (t.cadence_ms)(&s));
    }

    #[test_id(ts7wkhs)]
    #[test]
    fn roundvm_section_republishes_before_the_sections_max_age_lapses() {
        let reading = round_vm::section::Reading {
            passes: 3,
            infra_incomplete_share: 0.0,
            over_cap_share: 0.0,
            slots_in_use: vec![],
            oldest_leaves_in: None,
        };
        let answer = json(&reading);
        let (t, _, mut rig) = booted_at(roundvm_section::NAME, 0, vec![answer.clone()], |r| {
            r.double(roundvm_section::PUBLISH, move |_| Ok(answer.clone()))
        });
        assert_runs_at(t, &mut rig, roundvm_section::REFRESH_MS);
    }

    #[test_id(t5skn1i)]
    #[test]
    fn roundvm_section_runs_when_the_oldest_pass_leaves_the_window() {
        let reading = round_vm::section::Reading {
            passes: 3,
            infra_incomplete_share: 0.0,
            over_cap_share: 0.0,
            slots_in_use: vec![],
            oldest_leaves_in: Some(900),
        };
        let (t, _, mut rig) = booted_at(
            roundvm_section::NAME,
            0,
            vec![json(&reading), String::new()],
            |r| r,
        );
        assert_runs_at(t, &mut rig, 900_000);
    }
}
