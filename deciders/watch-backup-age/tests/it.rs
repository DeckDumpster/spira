//! `watch.backup_age` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by the cause it declares, asking `worker-host` for the stamps and
//! `worker-surfaces` for the mail, and resuming the state the earlier release journaled.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use deciders::watch_backup_age::{Alert, Db, Snapshot, CADENCE_MS, MAIL, OBSERVE};
use runtime::event::Registration;
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const MAX_AGE_S: &str = "7200";
const JOURNALED_STATE: &str = "watch.backup_age.state";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![
        ("SPIRA_LC_BACKUP_URL", "s3-backups"),
        ("SPIRA_LC_BACKUP_DB", "a b"),
        ("SPIRA_LC_BACKUP_MAX_AGE", MAX_AGE_S),
        ("SPIRA_LC_STORE_PATH", ""),
        ("SPIRA_RUN", "run"),
    ]
}

fn row() -> Registration {
    registration_with_row::<deciders::watch_backup_age::Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<deciders::watch_backup_age::Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn dbs(rows: &[(&str, Db)]) -> String {
    serde_json::to_string(&Snapshot::Dbs(rows.iter().map(|(n, d)| (n.to_string(), d.clone())).collect())).unwrap()
}

/// A rig whose observe answers `answers` in turn, the last one for every later ask.
fn rig(answers: Vec<String>) -> TaskRig {
    let at = Arc::new(AtomicUsize::new(0));
    TaskRig::new(1, row())
        .expect("the row boots")
        .double(OBSERVE, move |_| {
            Ok(answers[at.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1)].clone())
        })
        .double(MAIL, |_| Ok("sent".into()))
}

fn asked(rig: &TaskRig, name: &str) -> usize {
    rig.requested().iter().filter(|q| q.name == name).count()
}

fn mails(rig: &TaskRig) -> Vec<Alert> {
    rig.requested()
        .iter()
        .filter(|q| q.name == MAIL)
        .map(|q| serde_json::from_str(&q.input).unwrap())
        .collect()
}

#[test_id(t4tt513)]
#[test]
fn the_directory_alone_declares_the_stream_the_pool_of_the_mail_and_that_the_mail_runs_through_a_halt() {
    let (declared, _) = registration_with_row::<deciders::watch_backup_age::Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, "watch.backup_age");
    assert_eq!(declared.stream.as_deref(), Some("watch.backup_age"));
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.signal, [MAIL]);
    assert_eq!(declared.pools.get(MAIL), Some(&task_declaration::Pool::Store));
    assert_eq!(declared.pools.len(), 1, "the observe runs in the host pool, which is the default");
    assert_eq!(boot().0, "watch.backup_age");
}

#[test_id(t8uq49m)]
#[test]
fn a_wake_reads_the_stamps_and_a_stale_one_mails_red_once_across_the_wakes_after_it() {
    let stale = dbs(&[("a", Db::Stale { age: 9_000 })]);
    let mut rig = rig(vec![stale]);
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert_eq!((asked(&rig, OBSERVE), mails(&rig).len()), (1, 1));
    for _ in 0..3 {
        rig.advance(CADENCE_MS).unwrap();
        rig.tick(stream, boot().1).unwrap();
    }
    assert!(asked(&rig, OBSERVE) > 1, "each wake reads again");
    let sent = mails(&rig);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].subject.contains(&format!("RED: a store has no good backup within {MAX_AGE_S}s")));
    assert!(rig.requested().iter().all(|q| q.name != OBSERVE || !q.journaled), "the read is memory only");
}

#[test_id(t21h1u6)]
#[test]
fn red_journaled_by_the_earlier_release_is_not_mailed_again_and_clears_once_when_every_store_is_fresh() {
    let stale = dbs(&[("a", Db::Stale { age: 9_000 })]);
    let fresh = dbs(&[("a", Db::Ok { age: 5 })]);
    let mut rig = rig(vec![stale, fresh]);
    let (stream, tick) = boot();
    rig.deliver(stream, EventKind::new(JOURNALED_STATE, "\"Red\"")).unwrap();
    rig.tick(stream, tick).unwrap();
    assert_eq!((asked(&rig, OBSERVE), mails(&rig).len()), (1, 0), "still red: nothing is mailed twice");
    rig.advance(CADENCE_MS).unwrap();
    rig.tick(stream, boot().1).unwrap();
    let sent = mails(&rig);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].subject.contains("CLEAR: every store has a fresh backup again"));
}

#[test_id(tg117tq)]
#[test]
fn an_observe_that_failed_timed_out_or_was_lost_at_a_restart_mails_nothing_and_is_asked_again() {
    let mut failed = TaskRig::new(1, row()).unwrap().double(OBSERVE, |_| Err("worker-host exited".into()));
    let (stream, tick) = boot();
    failed.tick(stream, tick.clone()).unwrap();
    failed.advance(CADENCE_MS).unwrap();
    assert_eq!(asked(&failed, OBSERVE), 1, "no timer reads again");
    failed.tick(stream, tick.clone()).unwrap();
    assert_eq!((asked(&failed, OBSERVE), asked(&failed, MAIL)), (2, 0));

    let mut late = TaskRig::new(1, row()).unwrap().timing_out();
    late.tick(stream, tick.clone()).unwrap();
    assert_eq!(asked(&late, MAIL), 0);

    let mut lost = TaskRig::new(1, row()).unwrap().hanging(OBSERVE);
    lost.tick(stream, tick).unwrap();
    lost.reopen(row()).unwrap();
    lost.boot_again().unwrap();
    lost.advance(CADENCE_MS).unwrap();
    assert!(asked(&lost, OBSERVE) >= 2, "the next wake asks again");
    assert_eq!(asked(&lost, MAIL), 0);
}

struct Pins {
    config: BTreeMap<String, String>,
    run: std::path::PathBuf,
}

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.config
    }
    fn run_dir(&self) -> &Path {
        &self.run
    }
    fn queue_dir(&self) -> &Path {
        Path::new("")
    }
    fn repo_map(&self) -> &Path {
        Path::new("")
    }
    fn wiki(&self) -> &Path {
        Path::new("")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

#[test_id(ty60ovz)]
#[test]
fn the_row_wakes_on_the_run_directory_each_stores_drill_directory_and_the_control_stores_only_when_it_has_one() {
    let run = testkit::TempDir::new("backup-age-watch");
    let pins = |store: &str| Pins {
        config: config()
            .into_iter()
            .map(|(k, v)| (k.to_string(), if k == "SPIRA_LC_STORE_PATH" { store } else { v }.to_string()))
            .collect(),
        run: run.path().to_path_buf(),
    };
    let watched = |p: &Pins| task_kernel::decide::watched::<deciders::watch_backup_age::Decide, _>(p);
    let without = watched(&pins(""));
    for expected in [run.path().to_path_buf(), run.path().join("lc-backup/a"), run.path().join("lc-backup/b")] {
        assert!(without.contains(&expected), "{expected:?} in {without:?}");
    }
    assert!(!without.contains(&run.path().join("lc-backup/control")), "{without:?}");
    assert!(watched(&pins("store")).contains(&run.path().join("lc-backup/control")));
    let unset = Pins { run: std::path::PathBuf::new(), ..pins("store") };
    assert!(watched(&unset).is_empty());
}

#[test_id(t82d6al)]
#[test]
fn a_fresh_stamp_wakes_the_row_the_second_after_it_turns_stale_and_the_read_that_follows_mails_red() {
    let fresh = dbs(&[("a", Db::Ok { age: 7_190 })]);
    let stale = dbs(&[("a", Db::Stale { age: 7_201 })]);
    let mut rig = rig(vec![fresh, stale]);
    let (stream, tick) = boot();
    rig.tick(stream, tick).unwrap();
    assert_eq!((asked(&rig, OBSERVE), mails(&rig).len()), (1, 0));
    rig.advance(10_999).unwrap();
    assert_eq!(asked(&rig, OBSERVE), 1, "the stamp is not stale yet");
    rig.advance(1).unwrap();
    assert_eq!(asked(&rig, OBSERVE), 2, "woken at the moment it turns stale, not a cadence later");
    assert_eq!(mails(&rig).len(), 1);
}
