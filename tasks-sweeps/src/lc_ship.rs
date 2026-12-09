//! # lc.ship — contract
//!
//! Family C, ported. lc-serve stages the control store's revlog runs and snapshots under
//! `SPIRA_LC_SHIP_DIR/queue/`; this task uploads them in-process, so lc-serve starts no program.
//!
//! - **Tick:** every `SPIRA_LC_SHIP_SECS`. Single-flight per kind: a kind with a drain in flight
//!   is left alone, so at most one pass over `queue/revlog` and one over `queue/snapshot` runs at a
//!   time, and a long snapshot upload does not hold back the runs.
//! - **Observe:** `lc.ship.observe` counts what each kind of `queue/` holds. Nothing is asked of a
//!   store with no `SPIRA_LC_BACKUP_URL` or an empty queue.
//! - **Act:** `lc.ship.drain` runs `ship::drain_kind` on the runs, `lc.ship.drain_snapshot` on the
//!   snapshots and, ahead of them, their sums: oldest first, stopping at the first refusal so a retry is the same object. Any
//!   outcome returns its kind to idle, and a request past its deadline counts as idle, so a lost
//!   outcome cannot wedge the task.
//! - **Record:** every pass, refused or not, leaves `last-drain.json` in the ship directory: when, which kind, how many objects went, and the refusal or none.
//! - **Credentials:** the backup key in this process's environment, which the unit loads from the
//!   backup's environment file; `check-config` refuses an `s3://` destination without it.

use std::path::Path;
use std::time::Duration;

use runtime::event::EventKindTag;
use runtime::ports::Clock as _;
use serde::{Deserialize, Serialize};
use state_store_sqlite::durability::put::{Dest, S3Creds, Uploader};
use state_store_sqlite::durability::revlog::{REVLOG, SNAPSHOT, SUM};
use state_store_sqlite::durability::ship;

use task_kernel::kit::{Act, Cadence, Cfg, Decision, Input, Spec};

pub const NAME: &str = "lc.ship";
pub const STREAM: &str = "task.lc.ship";
pub const TICK: EventKindTag = "lc.ship.tick";
pub const STATE: EventKindTag = "lc.ship.state";

pub const OBSERVE: &str = "lc.ship.observe";
pub const DRAIN: &str = "lc.ship.drain";
pub const DRAIN_SNAPSHOT: &str = "lc.ship.drain_snapshot";
pub const EFFECTS: &[&str] = &[OBSERVE, DRAIN, DRAIN_SNAPSHOT];

pub const CADENCE_KEY: &str = "SPIRA_LC_SHIP_SECS";
pub const URL_KEY: &str = "SPIRA_LC_BACKUP_URL";
pub const DIR_KEY: &str = "SPIRA_LC_SHIP_DIR";
pub const KEYS: &[&str] = &[CADENCE_KEY, URL_KEY, DIR_KEY];

// batch-job: one upload, bounded by the object's size, not a round trip
pub const PUT_DEADLINE: Duration = Duration::from_secs(300);

pub const SPEC: Spec = Spec {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    probe: OBSERVE,
    probe_deadline_ms: 10_000,
    cadence_key: CADENCE_KEY,
    calendar: false,
    effects: EFFECTS,
    keys: KEYS,
    probe_input_key: None,
    jitter_key: None,
};

/// What one kind's queue holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    pub queued: u64,
    pub oldest: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub dir: String,
    pub revlog: Queue,
    pub snapshot: Queue,
}

/// Per kind, when its drain was asked for; `None` while idle.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub revlog: Option<u64>,
    pub snapshot: Option<u64>,
}

/// The last pass of either kind: `ship-dir/last-drain.json`, read by `watch.off_box` for the error.
pub const LAST_DRAIN: &str = "last-drain.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastDrain {
    pub at_ms: u64,
    pub kind: String,
    pub uploaded: u64,
    pub error: Option<String>,
}

const DRAIN_DEADLINE_MS: u64 = 3_600_000;

pub struct LcShip {
    pub cadence: Cadence,
    pub cfg: Cfg,
}

fn in_flight(asked: Option<u64>, now_ms: u64) -> Option<u64> {
    asked.filter(|at| {
        now_ms
            .checked_sub(*at)
            .is_some_and(|age| age < DRAIN_DEADLINE_MS)
    })
}

fn ask(
    kind: &str,
    effect: &str,
    dir: &str,
    q: &Queue,
    asked: Option<u64>,
    now_ms: u64,
) -> (Option<u64>, Option<Act>) {
    if let Some(at) = in_flight(asked, now_ms) {
        return (Some(at), None);
    }
    if q.queued == 0 {
        return (None, None);
    }
    (
        Some(now_ms),
        Some(Act {
            name: effect.into(),
            key: format!("lc.ship/{kind}/{}/{now_ms}", q.oldest),
            input: dir.into(),
            deadline_ms: DRAIN_DEADLINE_MS,
            probe: true,
        }),
    )
}

/// The staging queues the observe reads: a drain is staged by renaming a file into one.
pub fn files(s: &impl task_kernel::Settings) -> Vec<std::path::PathBuf> {
    let dir = ship::dir_at(s.task_config().get(DIR_KEY).cloned(), s.run_dir()).join("queue");
    [REVLOG, SNAPSHOT, SUM]
        .iter()
        .map(|k| dir.join(k))
        .collect()
}

pub fn decide(cfg: &Cfg, carry: &Carry, input: &Input<Snapshot>, now_ms: u64) -> Decision<Carry> {
    match input {
        Input::Fire => Ok((carry.clone(), vec![])),
        Input::Observed(s) => {
            let (revlog, runs) = ask(REVLOG, DRAIN, &s.dir, &s.revlog, carry.revlog, now_ms);
            let (snapshot, snaps) = ask(
                SNAPSHOT,
                DRAIN_SNAPSHOT,
                &s.dir,
                &s.snapshot,
                carry.snapshot,
                now_ms,
            );
            Ok((
                Carry { revlog, snapshot },
                runs.into_iter().chain(snaps).collect(),
            ))
        }
        Input::Outcome { effect, .. } if effect == DRAIN => Ok((
            Carry {
                revlog: None,
                ..carry.clone()
            },
            vec![],
        )),
        Input::Outcome { effect, .. } if effect == DRAIN_SNAPSHOT => Ok((
            Carry {
                snapshot: None,
                ..carry.clone()
            },
            vec![],
        )),
        Input::Outcome { effect, .. } => {
            Err(format!("{NAME}: an outcome of {effect} is not expected"))
        }
        Input::Lost(lost) => lost.as_failure(decide, cfg, carry, now_ms),
        Input::Ran(r) => Err(format!("{NAME}: no unit is expected, got {:?}", r.handle)),
    }
}

/// The runner of [`OBSERVE`]: what the staging directory holds, `queued: 0` with no destination.
pub fn observe(run: &Path, url: &str, dir: &str) -> Result<String, String> {
    let dir = ship::dir_at(Some(dir.to_string()), run);
    let mut snap = Snapshot {
        dir: dir.display().to_string(),
        ..Snapshot::default()
    };
    if !url.is_empty() {
        for (kind, q) in [(REVLOG, &mut snap.revlog), (SNAPSHOT, &mut snap.snapshot)] {
            let queued =
                |kind: &str| ship::names(&runtime::ports::RealFs, &dir.join("queue").join(kind));
            let mut names = queued(kind)?;
            if kind == SNAPSHOT {
                names.extend(queued(SUM)?);
                names.sort();
                names.dedup();
            }
            *q = Queue {
                queued: names.len() as u64,
                oldest: names.first().cloned().unwrap_or_default(),
            };
        }
    }
    serde_json::to_string(&snap).map_err(|e| e.to_string())
}

/// The runner of [`DRAIN`]: uploads the runs `dir` queues, in-process.
pub fn drain(
    url: &str,
    dir: &str,
    lookup: impl Fn(&str) -> Option<String>,
    part_bytes: u64,
) -> Result<String, String> {
    drain_of(REVLOG, url, dir, lookup, part_bytes)
}

/// The runner of [`DRAIN_SNAPSHOT`]: the same for the snapshots and their sums.
pub fn drain_snapshot(
    url: &str,
    dir: &str,
    lookup: impl Fn(&str) -> Option<String>,
    part_bytes: u64,
) -> Result<String, String> {
    drain_of(SNAPSHOT, url, dir, lookup, part_bytes)
}

fn drain_of(
    kind: &str,
    url: &str,
    dir: &str,
    lookup: impl Fn(&str) -> Option<String>,
    part_bytes: u64,
) -> Result<String, String> {
    let (uploaded, ran) = match upload(kind, url, dir, lookup, part_bytes) {
        Ok(n) => (n, Ok(format!("{n} object(s) uploaded"))),
        Err((n, e)) => (n, Err(e)),
    };
    let last = LastDrain {
        at_ms: runtime::ports::WallClock.now_ms(),
        kind: kind.into(),
        uploaded,
        error: ran.as_ref().err().cloned(),
    };
    let recorded = serde_json::to_vec(&last)
        .map_err(|e| e.to_string())
        .and_then(|b| {
            ship::write_durably(
                &runtime::ports::RealFs,
                &Path::new(dir).join(LAST_DRAIN),
                &b,
            )
        });
    ran.and_then(|said| recorded.map(|()| said))
}

/// The objects uploaded, or the refusal and how many went first.
fn upload(
    kind: &str,
    url: &str,
    dir: &str,
    lookup: impl Fn(&str) -> Option<String>,
    part_bytes: u64,
) -> Result<u64, (u64, String)> {
    let early = |e: String| (0, e);
    let dest = Dest::parse(url).map_err(early)?;
    let creds = match dest {
        Dest::S3 { .. } => Some(
            S3Creds::from_vars(lookup)
                .and_then(|c| c.with_part_bytes(part_bytes))
                .map_err(early)?,
        ),
        Dest::File(_) => None,
    };
    let put = Uploader {
        dest,
        creds,
        deadline: PUT_DEADLINE,
    };
    let sent =
        ship::drain_kind(&runtime::ports::RealFs, Path::new(dir), kind, &put).map_err(early)?;
    let n = sent.uploaded.len() as u64;
    match sent.failed {
        Some(e) => Err((n, format!("{n} object(s) uploaded, then: {e}"))),
        None => Ok(n),
    }
}

/// Whether this process could sign the uploads `lc.ship` would make: `Ok` unless the task acts on
/// an `s3://` destination and `lookup` lacks the key. No credential value is in the message.
pub fn check_credentials(
    mode: runtime::Mode,
    url: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    if mode != runtime::Mode::Act || url.is_empty() {
        return Ok(());
    }
    match Dest::parse(url).map_err(|e| format!("{NAME}: {URL_KEY}: {e}"))? {
        Dest::File(_) => Ok(()),
        Dest::S3 { .. } => S3Creds::from_vars(lookup)
            .map(|_| ())
            .map_err(|e| format!("{NAME}: {e}")),
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[];

task_kernel::hosted!(
    LcShip,
    off_journal,
    extra = {
        fn due_after_outcome(
            cfg: &Cfg,
            _carry: &Carry,
            effect: &str,
            ok: bool,
            now_ms: u64,
        ) -> Option<u64> {
            let retry = cfg.get(CADENCE_KEY)?.trim().parse::<u64>().ok()? * 1000;
            (!ok && effect != OBSERVE).then_some(now_ms + retry)
        }
    }
);

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: LcShip::boot,
        cadence_ms: task_kernel::kit::cadence_ms::<LcShip, S>,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |e, _, _| {
                observe(
                    e.run_dir(),
                    &crate::pinned(URL_KEY)?,
                    &crate::pinned(DIR_KEY)?,
                )
            }),
            (DRAIN, |_, _, s| {
                drain(
                    &crate::pinned(URL_KEY)?,
                    &s.input,
                    |k| std::env::var(k).ok(),
                    spira_config::process::cfg_parse("SPIRA_LC_BACKUP_PART_BYTES")?,
                )
            }),
            (DRAIN_SNAPSHOT, |_, _, s| {
                drain_snapshot(
                    &crate::pinned(URL_KEY)?,
                    &s.input,
                    |k| std::env::var(k).ok(),
                    spira_config::process::cfg_parse("SPIRA_LC_BACKUP_PART_BYTES")?,
                )
            }),
        ],
        keys: &[KEYS],
        wake: |_, w| runtime::Wake {
            arrivals: w.files.clone(),
            ..w
        },
        build: task_kernel::kit::build::<LcShip, S>,
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("lc.ship.observe", runtime::pools::EffectClass::Host),
    ("lc.ship.drain", runtime::pools::EffectClass::Host),
    ("lc.ship.drain_snapshot", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 10_000_000;

    fn cfg() -> Cfg {
        [(CADENCE_KEY, "30"), (URL_KEY, "s3://b/"), (DIR_KEY, "ship")]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn queue(queued: u64, oldest: &str) -> Queue {
        Queue {
            queued,
            oldest: oldest.into(),
        }
    }

    fn snap(revlog: Queue, snapshot: Queue) -> Snapshot {
        Snapshot {
            dir: "ship-dir".into(),
            revlog,
            snapshot,
        }
    }

    fn observed(carry: &Carry, s: Snapshot) -> (Carry, Vec<Act>) {
        decide(&cfg(), carry, &Input::Observed(s), NOW).unwrap()
    }

    #[test_id(t94yxyl)]
    #[test]
    fn a_kind_with_objects_queued_is_drained_by_its_own_effect_with_the_oldest_in_the_key() {
        let (c, acts) = observed(&Carry::default(), snap(queue(2, "r-1"), queue(1, "s-1")));
        assert_eq!((c.revlog, c.snapshot), (Some(NOW), Some(NOW)));
        let got: Vec<_> = acts
            .iter()
            .map(|a| {
                (
                    a.name.as_str(),
                    a.key.as_str(),
                    a.input.as_str(),
                    a.deadline_ms,
                    a.probe,
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                (
                    DRAIN,
                    format!("lc.ship/revlog/r-1/{NOW}").as_str(),
                    "ship-dir",
                    3_600_000,
                    true
                ),
                (
                    DRAIN_SNAPSHOT,
                    format!("lc.ship/snapshot/s-1/{NOW}").as_str(),
                    "ship-dir",
                    3_600_000,
                    true
                ),
            ]
        );
    }

    #[test_id(ttp92qt)]
    #[test]
    fn an_empty_queue_asks_for_nothing_and_stays_idle() {
        let (c, acts) = observed(&Carry::default(), snap(queue(0, ""), queue(0, "")));
        assert_eq!((c, acts.len()), (Carry::default(), 0));
    }

    #[test_id(tyztjse)]
    #[test]
    fn a_kind_with_a_drain_in_flight_is_left_alone_while_the_other_is_still_asked() {
        let carry = Carry {
            revlog: Some(NOW - 1_000),
            snapshot: None,
        };
        let (c, acts) = observed(&carry, snap(queue(5, "r"), queue(1, "s")));
        assert_eq!(c.revlog, Some(NOW - 1_000));
        assert_eq!(c.snapshot, Some(NOW));
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].name, DRAIN_SNAPSHOT);
    }

    #[test_id(t41kr0s)]
    #[test]
    fn a_drain_asked_longer_ago_than_its_deadline_counts_as_idle_and_is_asked_again() {
        let carry = Carry {
            revlog: Some(NOW - DRAIN_DEADLINE_MS),
            snapshot: None,
        };
        let (c, acts) = observed(&carry, snap(queue(1, "r"), queue(0, "")));
        assert_eq!(c.revlog, Some(NOW));
        assert_eq!(acts.len(), 1);
        let (c, acts) = observed(&carry, snap(queue(0, ""), queue(0, "")));
        assert_eq!((c.revlog, acts.len()), (None, 0));
    }

    #[test_id(t5l9pmp)]
    #[test]
    fn an_outcome_returns_only_its_own_kind_to_idle_whether_it_succeeded_or_not() {
        let busy = Carry {
            revlog: Some(1),
            snapshot: Some(2),
        };
        for ok in [true, false] {
            let out = |effect: &str| Input::Outcome {
                effect: effect.into(),
                ok,
                body: String::new(),
            };
            let (c, acts) = decide(&cfg(), &busy, &out(DRAIN), NOW).unwrap();
            assert_eq!((c.revlog, c.snapshot, acts.len()), (None, Some(2), 0));
            let (c, acts) = decide(&cfg(), &busy, &out(DRAIN_SNAPSHOT), NOW).unwrap();
            assert_eq!((c.revlog, c.snapshot, acts.len()), (Some(1), None, 0));
        }
    }

    #[test_id(txhwynr)]
    #[test]
    fn a_tick_changes_nothing_and_an_outcome_of_another_effect_is_refused() {
        let busy = Carry {
            revlog: Some(1),
            snapshot: None,
        };
        assert_eq!(
            decide(&cfg(), &busy, &Input::Fire, NOW).unwrap(),
            (busy.clone(), vec![])
        );
        let input = Input::Outcome {
            effect: OBSERVE.into(),
            ok: true,
            body: String::new(),
        };
        assert!(decide(&cfg(), &busy, &input, NOW)
            .unwrap_err()
            .contains("not expected"));
    }

    #[test_id(totk7qm)]
    #[test]
    fn a_drain_lost_at_restart_returns_its_kind_to_idle() {
        let busy = Carry {
            revlog: Some(1),
            snapshot: None,
        };
        let lost = Act {
            name: DRAIN.into(),
            input: String::new(),
            deadline_ms: 1,
            key: "k".into(),
            probe: true,
        };
        let (c, _) = decide(&cfg(), &busy, &Input::Lost(lost), NOW).unwrap();
        assert_eq!(c.revlog, None);
    }

    #[test_id(tjngv45)]
    #[test]
    fn a_failed_drain_is_retried_a_cadence_later_and_a_successful_or_observe_one_is_not() {
        let after = |effect, ok| {
            <LcShip as task_kernel::kit::Stub>::due_after_outcome(
                &cfg(),
                &Carry::default(),
                effect,
                ok,
                1_000,
            )
        };
        assert_eq!(after(DRAIN, false), Some(31_000));
        assert_eq!(after(DRAIN_SNAPSHOT, false), Some(31_000));
        assert_eq!(after(DRAIN, true), None);
        assert_eq!(after(OBSERVE, false), None);
    }

    #[test_id(teu1mui)]
    #[test]
    fn credentials_are_demanded_only_of_an_acting_task_with_an_s3_destination() {
        let none = |_: &str| None;
        assert!(check_credentials(runtime::Mode::Act, "s3://b/p", none).is_err());
        assert!(check_credentials(runtime::Mode::Act, "", none).is_ok());
        assert!(check_credentials(runtime::Mode::Act, "file:///x", none).is_ok());
        assert!(check_credentials(runtime::Mode::Observe, "s3://b/p", none).is_ok());
    }

    #[test_id(t5m6ern)]
    #[test]
    fn an_idle_tick_asks_for_the_observe_and_nothing_else_and_journals_nothing() {
        let idle = serde_json::to_string(&Snapshot::default()).unwrap();
        task_kernel::kit::testing::t2_silent::<LcShip>(
            &[
                (CADENCE_KEY, "2"),
                (URL_KEY, "s3://off-box/lc/"),
                (DIR_KEY, ""),
            ],
            &idle,
        );
    }
}
