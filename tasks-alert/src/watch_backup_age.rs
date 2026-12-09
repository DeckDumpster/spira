//! # watch.backup_age — contract
//!
//! watchd row `lc-backup` (`spira/watchers:91`), target `@SPIRA_HOME@/lc-backup.sh watch --interval 900`; pattern P1 (§3 of [[scheduler-consolidation-2026-11-03]]). Only the age alarm moves; the backup itself (`lc-backup.timer` → `lc-backup.sh run`) and the weekly drill (`lc-backup-drill.timer`) are separate installed units and are not this task.
//!
//! Catalogue differs: the watch loop forks no `aws`. It reads local stamp files and mails the operator (`spira/lc-backup.sh:328-337`, `mail send operator --kind alert`); it never writes the Concierge inbox. Children: `lib.sh`, `mail`, `date`, `tr`, `grep`.
//!
//! ## Tick
//!
//! - Cadence 900 s (`spira/watchers:91`; loop `:367-385`). Natural extra wake: `lc-backup.service` finishing (a `unit.ran` from S6/S9) (unverified wiring). Single-flight.
//!
//! ## Observe
//!
//! `watch.backup_age.observe` (host class) returns:
//!
//! ```text
//! Snapshot { dbs: Vec<(name, Ok{age} | Stale{age} | Never | Unreadable)> } | NoDestination | NoDatabase
//! ```
//!
//! - `NoDestination` when `SPIRA_LC_BACKUP_URL` is empty (`:174`); `NoDatabase` when `SPIRA_LC_BACKUP_DB` names none (`:175`).
//! - Per db, the stamp `$SPIRA_RUN/lc-backup.<db>.ok` (`:52`), whose first field is the epoch of the last good upload. It is written only by the backup run after a successful `spira-lc admin-dolt-ship` (`:117-120`), so it is the backup component's own record of success, not a re-derivation. Absent → `Never` (`:162`); non-numeric → `Unreadable` (`:164`); age > `SPIRA_LC_BACKUP_MAX_AGE` → `Stale` (`:167`).
//!
//! Each store also gets a `drill:<db>` entry from `$SPIRA_RUN/lc-backup/<db>/drill.ok`, the epoch the weekly drill last passed (a failed drill truncates `drill.verdict`, so the stamp is kept apart). Past `DRILL_STALE_S` (eight days: one weekly slot plus a day) it is `Stale`; ages under that are `Ok`; no stamp is `Never`, so a store whose drill has never passed is red. With `SPIRA_LC_STORE_PATH` set, the control store's drill is watched the same way as `drill:control` from `lc-backup/control/drill.ok`.
//!
//! ## Decide
//!
//! - Aggregate: `ok` only when every db is `Ok` (`_lcb_all_ok`, `:184`); `NoDestination`, `NoDatabase`, `Never`, `Stale`, `Unreadable` are all red (`:340-341`).
//! - Carry `watch.backup_age.state` = `Ok | Red` — today `run/watchd/lc-backup.state` (`:47`, rewritten each tick `:350-351`).
//! - `Red` and prev ≠ `Red` → "RED: a store has no good backup within <MAX>s (<db: state;…>) — losing its disk now loses its data and history" (`:346`).
//! - `Ok` and prev = `Red` → "CLEAR: every store has a fresh backup again (<db: state;…>)" (`:348`).
//! - Fixtures: `lc-backup.sh age --now EPOCH` (`:186-198`) is the seam. The run, drill deferral and registry copy are not covered by a test now. New: all ok; one stale; never; unreadable stamp; no destination; crossing and clear.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `watch.backup_age.observe` | host | 5 s | (probe) | — |
//! | `watch.backup_age.mail` | store (mail through the bead store) | 10 s | `backup_age/<state event id>` | empty text |
//!
//! Mail today (`lc-backup.sh:330-336`): mailbox `operator`, From `LC Backup <lc-backup@spira>`, Subject `lc-backup: <line>`, kind `alert`, body `## Alert\n<line>`. The runtime's `operator.note` runner (`spira-runtime/src/lib.rs:86`) fixes kind `note`, From `Deploy Verdict` and `digest: true`, so it cannot carry an alert; this is its own runner on `mail::cmds::send`, or `operator.note` generalised to take kind and From (an S2 shared change; decision).
//!
//! This row has no inbox line today and gains none: it alerts the operator, not the Concierge. The stdout copy (`:329`) lands in `run/watchd/lc-backup.log`. Readers of that log: none by name in the release or `run/concierge-notes` (hits for `lc-backup.log` are the backup run's own `$SPIRA_RUN/lc-backup.log`, a different file, `:138`); watchd's generic walkers only; no cursor exists. Dropped.
//!
//! Health (`lc-backup.sh health`, `:354-365`) → S13 `scheduler status`.
//!
//! ## Silence
//!
//! State unchanged → probe only; no `Emit` (today the state file is rewritten every tick), no mail.
//!
//! ## Replaces
//!
//! - The `lc-backup` watcher row and its unit.
//! - Children: `bash lib.sh` (`:45`), `mail send` (`:330`), `date`, `tr`, `grep`.
//! - Files retired: `run/watchd/lc-backup.{state,health,log,restarts}`. Kept: `run/lc-backup.<db>.ok` (written by the run).
//! - Config pinned: `SPIRA_LC_BACKUP_URL`, `SPIRA_LC_BACKUP_DB`, `SPIRA_LC_BACKUP_MAX_AGE` (default 50400), `SPIRA_LC_STORE_PATH`, `SPIRA_RUN`.
//!
//! ## Reverse
//!
//! Release rollback restores unit and row; `Observe` mode shadows the mail.

use runtime::event::*;
use serde::{Deserialize, Serialize};
use spira_config::process::{cfg, cfg_parse};

use crate::alert::Alert;
use task_kernel::pattern;

pub const NAME: &str = "watch.backup_age";
pub const STREAM: &str = "watch.backup_age";
pub const TICK: EventKindTag = "watch.backup_age.tick";
pub const STATE: EventKindTag = "watch.backup_age.state";
pub const OBSERVE: &str = "watch.backup_age.observe";
pub const MAIL: &str = "watch.backup_age.mail";
pub const EFFECTS: &[&str] = &[OBSERVE, MAIL];
pub const KEYS: &[&str] = &[
    "SPIRA_LC_BACKUP_URL",
    "SPIRA_LC_BACKUP_DB",
    "SPIRA_LC_BACKUP_MAX_AGE",
    "SPIRA_LC_STORE_PATH",
    "SPIRA_RUN",
];
/// `--interval 900`.
pub const CADENCE_MS: u64 = 900_000;
const OBSERVE_DEADLINE_MS: u64 = 5_000;
const MAIL_DEADLINE_MS: u64 = 10_000;
/// The mail as `lc-backup.sh:330-336` sent it.
pub const MAILBOX: &str = "operator";
pub const FROM: &str = "LC Backup <lc-backup@spira>";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub url: String,
    pub db: String,
    pub max_age_s: u64,
    /// The control store's path; non-empty when this box runs one, so its drill is watched too.
    pub lc_store_path: String,
    pub run: String,
}

impl Config {
    pub fn pinned() -> Result<Config, String> {
        Ok(Config {
            url: cfg("SPIRA_LC_BACKUP_URL")?,
            db: cfg("SPIRA_LC_BACKUP_DB")?,
            max_age_s: cfg_parse("SPIRA_LC_BACKUP_MAX_AGE")?,
            lc_store_path: cfg("SPIRA_LC_STORE_PATH")?,
            run: cfg("SPIRA_RUN")?,
        })
    }
}

/// One store's last good upload, from its `lc-backup.<db>.ok` stamp.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Db {
    Ok { age: u64 },
    Stale { age: u64 },
    Never,
    Unreadable,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Snapshot {
    Dbs(Vec<(String, Db)>),
    NoDestination,
    NoDatabase,
}

/// Today's `run/watchd/lc-backup.state`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Carry {
    #[default]
    Ok,
    Red,
}

/// `Ok` only when every store is; a crossing to `Red` mails RED, the way back mails CLEAR.
pub fn decide(
    carry: &Carry,
    snap: &Snapshot,
    now_ms: u64,
    cfg: &Config,
) -> (Carry, Vec<EffectSpec>) {
    let state = if all_ok(snap) { Carry::Ok } else { Carry::Red };
    let out = measured(snap);
    let drill_late = matches!(snap, Snapshot::Dbs(dbs) if dbs.iter().any(|(n, d)| n.starts_with("drill:") && !matches!(d, Db::Ok { .. })));
    let line = match (state, carry) {
        (Carry::Red, Carry::Ok) if drill_late => format!("RED: a store's restore drill has not passed within {DRILL_STALE_S}s ({out}) — its backups are unproven to restore"),
        (Carry::Red, Carry::Ok) => format!("RED: a store has no good backup within {}s ({out}) — losing its disk now loses its data and history", cfg.max_age_s),
        (Carry::Ok, Carry::Red) => format!("CLEAR: every store has a fresh backup again ({out})"),
        _ => return (state, vec![]),
    };
    (
        state,
        vec![
            Alert::of(MAILBOX, FROM, "lc-backup", "alert", &line).effect(
                MAIL,
                format!("{NAME}:{now_ms}"),
                MAIL_DEADLINE_MS,
            ),
        ],
    )
}

/// `_lcb_all_ok`: every store measured, and every one `ok`.
fn all_ok(snap: &Snapshot) -> bool {
    matches!(snap, Snapshot::Dbs(dbs) if dbs.iter().all(|(_, d)| matches!(d, Db::Ok { .. })))
}

/// `_lcb_measure`'s lines joined by `;`, as `_lcb_tick` folded them; one unreadable stamp makes
/// the whole measure `unreadable`, as its non-zero exit did.
pub fn measured(snap: &Snapshot) -> String {
    match snap {
        Snapshot::NoDestination => "no-destination".into(),
        Snapshot::NoDatabase => "no-database".into(),
        Snapshot::Dbs(dbs) if dbs.iter().any(|(_, d)| *d == Db::Unreadable) => "unreadable".into(),
        Snapshot::Dbs(dbs) => dbs
            .iter()
            .map(|(name, d)| match d {
                Db::Ok { age } => format!("{name}: ok {age}"),
                Db::Stale { age } => format!("{name}: stale {age}"),
                Db::Never => format!("{name}: never"),
                Db::Unreadable => format!("{name}: unreadable"),
            })
            .collect::<Vec<_>>()
            .join(";"),
    }
}

/// `_lcb_measure_db`: the stamp's first field against `now_s`.
pub fn measure_db(stamp: Option<&str>, now_s: u64, max_age_s: u64) -> Db {
    let Some(text) = stamp else { return Db::Never };
    match text
        .split_whitespace()
        .next()
        .filter(|t| t.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|t| t.parse::<u64>().ok())
    {
        None => Db::Unreadable,
        Some(t) if now_s.saturating_sub(t) > max_age_s => Db::Stale { age: now_s - t },
        Some(t) => Db::Ok {
            age: now_s.saturating_sub(t),
        },
    }
}

/// The weekly drill is stale past eight days: one weekly slot plus a day.
pub const DRILL_STALE_S: u64 = 8 * 24 * 3600;

/// `lc-backup/<db>/drill.ok`, the epoch a drill last passed (kept across a failed drill, which
/// truncates `drill.verdict`), against `now_s`.
pub fn measure_drill(stamp: Option<&str>, now_s: u64) -> Db {
    measure_db(stamp, now_s, DRILL_STALE_S)
}

/// The stamps the observe reads: the run dir for `lc-backup.<db>.ok`, and each store's drill directory.
pub fn files<S: task_kernel::Settings>(s: &S) -> Vec<std::path::PathBuf> {
    let Ok(cfg) = Config::pinned() else {
        return vec![];
    };
    let run = s.run_dir();
    let stores = cfg
        .db
        .split_whitespace()
        .map(|db| run.join("lc-backup").join(db))
        .chain((!cfg.lc_store_path.is_empty()).then(|| run.join("lc-backup/control")));
    std::iter::once(run.to_path_buf()).chain(stores).collect()
}

/// The first moment a fresh stamp turns stale: a second past its limit, the bound `measure_db` judges strictly past.
pub fn due(snap: &Snapshot, now_ms: u64, cfg: &Config) -> Option<u64> {
    let Snapshot::Dbs(dbs) = snap else {
        return None;
    };
    dbs.iter()
        .filter_map(|(name, d)| match d {
            Db::Ok { age } => Some(
                now_ms
                    + (if name.starts_with("drill:") {
                        DRILL_STALE_S
                    } else {
                        cfg.max_age_s
                    })
                    .saturating_sub(*age)
                        * 1000
                    + 1000,
            ),
            _ => None,
        })
        .min()
}

/// The observe runner: each configured store's `lc-backup.<db>.ok` stamp under the run dir.
pub fn observe() -> Result<String, String> {
    let now_s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    serde_json::to_string(&observe_at(&Config::pinned()?, now_s)).map_err(|e| e.to_string())
}

/// What the stamps under `cfg.run` say at `now_s`.
pub fn observe_at(cfg: &Config, now_s: u64) -> Snapshot {
    let dbs: Vec<&str> = cfg.db.split_whitespace().collect();
    if cfg.url.is_empty() {
        return Snapshot::NoDestination;
    }
    if dbs.is_empty() {
        return Snapshot::NoDatabase;
    }
    let read = |rel: String| std::fs::read_to_string(std::path::Path::new(&cfg.run).join(rel)).ok();
    let backups = dbs.iter().map(|db| {
        (
            db.to_string(),
            measure_db(
                read(format!("lc-backup.{db}.ok")).as_deref(),
                now_s,
                cfg.max_age_s,
            ),
        )
    });
    let drills = dbs.iter().map(|db| {
        (
            format!("drill:{db}"),
            measure_drill(read(format!("lc-backup/{db}/drill.ok")).as_deref(), now_s),
        )
    });
    let control = (!cfg.lc_store_path.is_empty()).then(|| {
        (
            "drill:control".to_string(),
            measure_drill(read("lc-backup/control/drill.ok".into()).as_deref(), now_s),
        )
    });
    Snapshot::Dbs(backups.chain(drills).chain(control).collect())
}

pub struct WatchBackupAge {
    pub config: Result<Config, String>,
}

impl WatchBackupAge {
    pub fn new(config: Config) -> Self {
        WatchBackupAge { config: Ok(config) }
    }

    pub fn pinned() -> Self {
        WatchBackupAge {
            config: Config::pinned(),
        }
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("watch.backup_age/boot", STREAM, EventKind::new(TICK, ""))
    }

    pub fn registration(self) -> Registration {
        let refused = self.config.as_ref().err().cloned();
        Registration::new(NAME, self)
            .with_refused(refused)
            .with_rows(RowCodec {
                stream: STREAM,
                also: &[],
                tag: STATE,
                split: runtime::rows::split_whole,
                join: runtime::rows::join_whole,
            })
    }
}

impl Handler for WatchBackupAge {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        if ev.kind.tag == TICK {
            return pattern::tick(
                ev,
                OBSERVE,
                String::new(),
                OBSERVE_DEADLINE_MS,
                ev.at + CADENCE_MS,
            );
        }
        pattern::on_answer_due(
            ctx,
            view,
            ev,
            OBSERVE,
            STATE,
            &self.config,
            decide,
            |_, snap, now, cfg| due(snap, now, cfg),
        )
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[MAIL],
        boot: WatchBackupAge::boot,
        cadence_ms: |_| CADENCE_MS,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (OBSERVE, |_, _, _| observe()),
            (MAIL, |e, _, s| crate::alert::send(e, &s.input)),
        ],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |_| WatchBackupAge::pinned().registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("watch.backup_age.mail", runtime::pools::EffectClass::Store),
    (
        "watch.backup_age.observe",
        runtime::pools::EffectClass::Host,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::taskrig::TaskRig;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn config() -> Config {
        Config {
            url: "s3://x".into(),
            db: "a b".into(),
            max_age_s: 1000,
            lc_store_path: String::new(),
            run: "nowhere".into(),
        }
    }

    fn dbs(rows: &[(&str, Db)]) -> Snapshot {
        Snapshot::Dbs(
            rows.iter()
                .map(|(n, d)| (n.to_string(), d.clone()))
                .collect(),
        )
    }

    fn mailed(acts: &[EffectSpec]) -> Vec<Alert> {
        acts.iter()
            .inspect(|a| assert_eq!(a.name, MAIL))
            .map(|a| serde_json::from_str(&a.input).unwrap())
            .collect()
    }

    fn rig(answers: Vec<Snapshot>) -> TaskRig {
        let at = Arc::new(AtomicUsize::new(0));
        let bodies: Vec<String> = answers
            .iter()
            .map(|s| serde_json::to_string(s).unwrap())
            .collect();
        TaskRig::new(1, WatchBackupAge::new(config()).registration())
            .unwrap()
            .double(OBSERVE, move |_| {
                let i = at.fetch_add(1, Ordering::SeqCst).min(bodies.len() - 1);
                Ok(bodies[i].clone())
            })
            .double(MAIL, |_| Ok("sent".into()))
    }

    fn boot() -> EventKind {
        EventKind::new(TICK, "")
    }

    fn mails(rig: &TaskRig) -> Vec<Alert> {
        rig.requested()
            .iter()
            .filter(|r| r.name == MAIL)
            .map(|r| serde_json::from_str(&r.input).unwrap())
            .collect()
    }

    fn states(rig: &TaskRig) -> Vec<Carry> {
        rig.journaled()
            .iter()
            .filter(|e| e.kind.tag == STATE)
            .map(|e| serde_json::from_str(&e.kind.body).unwrap())
            .collect()
    }

    #[test_id(tabu48w)]
    #[test]
    fn a_missing_stamp_is_never_and_a_non_numeric_one_is_unreadable() {
        assert_eq!(measure_db(None, 5000, 1000), Db::Never);
        assert_eq!(measure_db(Some("soon\n"), 5000, 1000), Db::Unreadable);
        assert_eq!(measure_db(Some("12x"), 5000, 1000), Db::Unreadable);
        assert_eq!(measure_db(Some(""), 5000, 1000), Db::Unreadable);
    }

    #[test_id(t5u82ah)]
    #[test]
    fn a_stamp_is_stale_only_strictly_past_the_limit() {
        assert_eq!(measure_db(Some("4000"), 5000, 1000), Db::Ok { age: 1000 });
        assert_eq!(
            measure_db(Some("3999"), 5000, 1000),
            Db::Stale { age: 1001 }
        );
    }

    #[test_id(tf2xe0m)]
    #[test]
    fn only_the_first_field_of_a_stamp_is_the_epoch_and_a_future_stamp_is_age_zero() {
        assert_eq!(
            measure_db(Some("4500 uploaded ok"), 5000, 1000),
            Db::Ok { age: 500 }
        );
        assert_eq!(measure_db(Some("6000"), 5000, 1000), Db::Ok { age: 0 });
    }

    #[test_id(tojoj41)]
    #[test]
    fn a_drill_stamp_goes_stale_after_eight_days_not_the_backup_limit() {
        let now = 10 * 86_400;
        assert_eq!(
            measure_drill(Some(&(now - DRILL_STALE_S).to_string()), now),
            Db::Ok { age: DRILL_STALE_S }
        );
        assert_eq!(
            measure_drill(Some(&(now - DRILL_STALE_S - 1).to_string()), now),
            Db::Stale {
                age: DRILL_STALE_S + 1
            }
        );
        assert_eq!(measure_drill(None, now), Db::Never);
    }

    #[test_id(thw0vka)]
    #[test]
    fn fresh_stores_on_an_ok_carry_stay_silent() {
        let snap = dbs(&[("a", Db::Ok { age: 1 }), ("drill:a", Db::Ok { age: 1 })]);
        assert_eq!(decide(&Carry::Ok, &snap, 7, &config()), (Carry::Ok, vec![]));
    }

    #[test_id(trkpc3y)]
    #[test]
    fn a_store_going_stale_mails_red_once_to_the_operator_with_the_limit_and_the_measure() {
        let snap = dbs(&[("a", Db::Stale { age: 2000 }), ("b", Db::Ok { age: 5 })]);
        let (carry, acts) = decide(&Carry::Ok, &snap, 42, &config());
        assert_eq!(carry, Carry::Red);
        assert_eq!(acts.len(), 1);
        assert_eq!(acts[0].key, format!("{NAME}:42"));
        assert_eq!(acts[0].deadline_ms, MAIL_DEADLINE_MS);
        let [a] = &mailed(&acts)[..] else { panic!() };
        assert_eq!((a.mailbox.as_str(), a.from.as_str()), (MAILBOX, FROM));
        assert_eq!(a.kind, "alert");
        assert!(
            a.subject
                .starts_with("lc-backup: RED: a store has no good backup within 1000s"),
            "{}",
            a.subject
        );
        assert!(a.subject.contains("a: stale 2000;b: ok 5"), "{}", a.subject);
    }

    #[test_id(tfu04t5)]
    #[test]
    fn a_red_carry_that_is_still_red_does_not_mail_again() {
        let snap = dbs(&[("a", Db::Never)]);
        assert_eq!(
            decide(&Carry::Red, &snap, 7, &config()),
            (Carry::Red, vec![])
        );
    }

    #[test_id(tsl2huc)]
    #[test]
    fn every_store_fresh_again_on_a_red_carry_mails_clear_once() {
        let snap = dbs(&[("a", Db::Ok { age: 3 })]);
        let (carry, acts) = decide(&Carry::Red, &snap, 9, &config());
        assert_eq!(carry, Carry::Ok);
        let [a] = &mailed(&acts)[..] else { panic!() };
        assert!(
            a.subject
                .starts_with("lc-backup: CLEAR: every store has a fresh backup again (a: ok 3)"),
            "{}",
            a.subject
        );
    }

    #[test_id(ts7et4h)]
    #[test]
    fn a_never_backed_up_store_and_a_late_drill_are_both_red() {
        for (snap, what) in [
            (dbs(&[("a", Db::Never)]), "no good backup"),
            (
                dbs(&[("a", Db::Ok { age: 1 }), ("drill:a", Db::Never)]),
                "restore drill has not passed",
            ),
            (
                dbs(&[(
                    "drill:control",
                    Db::Stale {
                        age: DRILL_STALE_S + 1,
                    },
                )]),
                "restore drill has not passed",
            ),
        ] {
            let (carry, acts) = decide(&Carry::Ok, &snap, 1, &config());
            assert_eq!(carry, Carry::Red);
            assert!(mailed(&acts)[0].subject.contains(what), "{snap:?}");
        }
    }

    #[test_id(t8sihb4)]
    #[test]
    fn an_unconfigured_destination_or_database_is_red_and_named_in_the_mail() {
        for (snap, named) in [
            (Snapshot::NoDestination, "no-destination"),
            (Snapshot::NoDatabase, "no-database"),
        ] {
            let (carry, acts) = decide(&Carry::Ok, &snap, 1, &config());
            assert_eq!(carry, Carry::Red);
            assert!(mailed(&acts)[0].subject.contains(named));
        }
    }

    #[test_id(txyiykz)]
    #[test]
    fn one_unreadable_stamp_collapses_the_measure_to_unreadable() {
        let snap = dbs(&[("a", Db::Ok { age: 1 }), ("b", Db::Unreadable)]);
        assert_eq!(measured(&snap), "unreadable");
        assert_eq!(decide(&Carry::Ok, &snap, 1, &config()).0, Carry::Red);
    }

    #[test_id(t9ervwz)]
    #[test]
    fn a_fresh_stamp_is_due_a_second_after_it_turns_stale() {
        let snap = dbs(&[("a", Db::Ok { age: 400 })]);
        assert_eq!(due(&snap, 5_000, &config()), Some(5_000 + 600_000 + 1_000));
    }

    #[test_id(txmm2uz)]
    #[test]
    fn the_earliest_of_the_backup_and_drill_expiries_is_due() {
        let snap = dbs(&[("drill:a", Db::Ok { age: 0 }), ("a", Db::Ok { age: 900 })]);
        assert_eq!(due(&snap, 0, &config()), Some(101_000));
        let drill_only = dbs(&[(
            "drill:a",
            Db::Ok {
                age: DRILL_STALE_S - 10,
            },
        )]);
        assert_eq!(due(&drill_only, 0, &config()), Some(11_000));
    }

    #[test_id(tr7kfbn)]
    #[test]
    fn nothing_is_due_when_no_store_is_fresh() {
        let snap = dbs(&[
            ("a", Db::Stale { age: 5000 }),
            ("b", Db::Never),
            ("c", Db::Unreadable),
        ]);
        assert_eq!(due(&snap, 0, &config()), None);
        assert_eq!(due(&Snapshot::NoDestination, 0, &config()), None);
        assert_eq!(due(&Snapshot::NoDatabase, 0, &config()), None);
    }

    #[test_id(t8gnu3t)]
    #[test]
    fn a_tick_probes_the_stamps_and_arms_the_next_tick_a_cadence_later() {
        let mut rig = rig(vec![dbs(&[("a", Db::Ok { age: 1 })])]);
        rig.tick(STREAM, boot()).unwrap();
        let probes = |r: &TaskRig| r.requested().iter().filter(|q| q.name == OBSERVE).count();
        assert_eq!(probes(&rig), 1);
        assert!(rig.requested().iter().all(|r| !r.journaled));
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(probes(&rig), 2);
    }

    #[test_id(tqfchyr)]
    #[test]
    fn a_stale_answer_records_red_and_mails_the_operator_once_across_ticks() {
        let mut rig = rig(vec![dbs(&[("a", Db::Stale { age: 2000 })])]);
        rig.tick(STREAM, boot()).unwrap();
        assert_eq!(states(&rig), vec![Carry::Red]);
        assert_eq!(mails(&rig).len(), 1);
        rig.advance(3 * CADENCE_MS).unwrap();
        assert_eq!(states(&rig), vec![Carry::Red]);
        assert_eq!(mails(&rig).len(), 1);
    }

    #[test_id(tpgt83o)]
    #[test]
    fn a_fresh_answer_after_red_records_ok_and_mails_clear() {
        let mut rig = rig(vec![
            dbs(&[("a", Db::Never)]),
            dbs(&[("a", Db::Ok { age: 1 })]),
        ]);
        rig.tick(STREAM, boot()).unwrap();
        rig.advance(CADENCE_MS).unwrap();
        assert_eq!(states(&rig), vec![Carry::Red, Carry::Ok]);
        let sent = mails(&rig);
        assert_eq!(sent.len(), 2);
        assert!(sent[1].subject.contains("CLEAR"));
    }

    #[test_id(t9cysf9)]
    #[test]
    fn a_fresh_answer_on_a_fresh_carry_journals_no_state_and_mails_nothing() {
        let mut rig = rig(vec![dbs(&[("a", Db::Ok { age: 1 })])]);
        rig.tick(STREAM, boot()).unwrap();
        rig.advance(CADENCE_MS).unwrap();
        assert!(states(&rig).is_empty());
        assert!(mails(&rig).is_empty());
    }

    #[test_id(typzbrr)]
    #[test]
    fn a_failed_or_timed_out_observe_decides_nothing() {
        let mut failed = TaskRig::new(1, WatchBackupAge::new(config()).registration())
            .unwrap()
            .double(OBSERVE, |_| Err("no".into()));
        failed.tick(STREAM, boot()).unwrap();
        assert!(states(&failed).is_empty() && mails(&failed).is_empty());
        let mut late = TaskRig::new(1, WatchBackupAge::new(config()).registration())
            .unwrap()
            .timing_out();
        late.tick(STREAM, boot()).unwrap();
        assert!(states(&late).is_empty() && mails(&late).is_empty());
    }

    #[test_id(txssxza)]
    #[test]
    fn a_config_that_did_not_resolve_acts_on_no_answer() {
        let reg = WatchBackupAge {
            config: Err("SPIRA_RUN unset".into()),
        }
        .registration();
        let mut rig = TaskRig::new(1, reg).unwrap().double(OBSERVE, |_| {
            Ok(serde_json::to_string(&Snapshot::NoDatabase).unwrap())
        });
        rig.tick(STREAM, boot()).unwrap();
        assert!(states(&rig).is_empty() && mails(&rig).is_empty());
    }
}
