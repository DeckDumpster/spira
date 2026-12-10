//! `mail.wake` through the scheduler's own call path: the row composed from its directory's
//! declaration alone, woken by a `mail.arrived` or a change in a registered mailbox, asking
//! `worker-surfaces` for the unread count and the wake, and resuming the state the earlier release
//! journaled.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use deciders::mail_wake::{Arrived, Decide, Look, Unread, Wake, ARRIVED, OBSERVE, WAKE};
use runtime::event::{Plane, Registration};
use runtime::taskrig::TaskRig;
use runtime::EventKind;

use super::registration_with_row;

const DECLARATION: &str = include_str!("../task.toml");
const ROW: &str = include_str!("../row.toml");
const JOURNALED_STATE: &str = "mail.wake.state";

fn config() -> Vec<(&'static str, &'static str)> {
    vec![
        ("SPIRA_MAIL_READERS", "reader-box=wake-the-reader --now\nquiet=\n"),
        ("SPIRA_MAIL", "maildirs"),
        ("SPIRA_MAIL_SETTLE", "7"),
        ("SPIRA_MAIL_SETTLE_EVENT", "2"),
        ("SPIRA_MAIL_WAKE_BACKOFF", "11 22"),
    ]
}

fn row() -> Registration {
    registration_with_row::<Decide>(DECLARATION, ROW, &config()).1
}

fn boot() -> (&'static str, EventKind) {
    let declared = registration_with_row::<Decide>(DECLARATION, ROW, &config()).0;
    let (_, stream, tick) = task_kernel::decide::boot_on(
        &declared.name,
        declared.stream.as_deref(),
        declared.tick.as_deref(),
    );
    (stream, tick)
}

fn unread(count: usize) -> Result<String, String> {
    serde_json::to_string(&Unread { count, oldest_age_s: 3 }).map_err(|e| e.to_string())
}

fn named<'a>(rig: &'a TaskRig, name: &str) -> Vec<&'a runtime::taskrig::Requested> {
    rig.requested().iter().filter(|q| q.name == name).collect()
}

fn arrival(kind_event: bool) -> EventKind {
    let a = Arrived { mailbox: "reader-box".into(), kind_event };
    EventKind::new(ARRIVED, &serde_json::to_string(&a).unwrap())
}

#[test_id(tldjkv1)]
#[test]
fn the_directory_alone_declares_the_stream_the_tick_and_that_both_requests_run_through_a_halt() {
    let (declared, reg) = registration_with_row::<Decide>(DECLARATION, ROW, &config());
    assert_eq!(declared.name, "mail.wake");
    assert_eq!(declared.period, None, "a task runs on a cause, not on a period");
    assert_eq!(declared.effects, [OBSERVE, WAKE]);
    assert!(declared.pools.is_empty(), "the requests run in the host pool, the default");
    for request in [OBSERVE, WAKE] {
        assert_eq!(reg.plane_of(request), Plane::Signal, "{request}");
    }
    assert_eq!(boot(), ("task.mail.wake", EventKind::new("mail.wake.boot", "")));
}

struct Pins(BTreeMap<String, String>);

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        Path::new("run")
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

#[test_id(tctawkq)]
#[test]
fn the_row_wakes_on_the_new_and_cur_of_each_reader_with_a_command_and_no_other_mailbox() {
    let pins = Pins(config().iter().map(|(k, v)| (k.to_string(), v.to_string())).collect());
    assert_eq!(
        task_kernel::decide::watched::<Decide, _>(&pins),
        [PathBuf::from("maildirs/reader-box/new"), PathBuf::from("maildirs/reader-box/cur")]
    );
    let none = Pins(config().iter().map(|(k, v)| (k.to_string(), if *k == "SPIRA_MAIL_READERS" { "" } else { v }.to_string())).collect());
    assert!(task_kernel::decide::watched::<Decide, _>(&none).is_empty());
}

#[test_id(tjlu9eu)]
#[test]
fn an_arrival_is_looked_at_after_its_settle_window_and_one_unread_message_asks_one_wake() {
    let mut rig = TaskRig::new(1, row())
        .unwrap()
        .double(OBSERVE, |_| unread(1))
        .double(WAKE, |_| Ok("sent".into()));
    rig.deliver("mail/reader-box", arrival(false)).unwrap();
    assert!(rig.requested().is_empty(), "the settle window has not ended");
    rig.advance(7_000).unwrap();
    let wakes = named(&rig, WAKE);
    assert_eq!(wakes.len(), 1, "{:?}", rig.requested());
    let wake: Wake = serde_json::from_str(&wakes[0].input).unwrap();
    assert_eq!(wake.mailbox, "reader-box");
    assert_eq!(&wake.argv[..2], ["wake-the-reader", "--now"]);
    assert_eq!(wakes[0].at, 7_000);
    rig.deliver("mail/quiet", arrival(false)).unwrap();
    rig.advance(60_000).unwrap();
    assert!(named(&rig, OBSERVE).iter().all(|q| serde_json::from_str::<Look>(&q.input).unwrap().mailbox == "reader-box"));
}

#[test_id(tpj95z4)]
#[test]
fn a_wake_is_asked_again_after_its_backoff_step_whether_it_sent_or_failed() {
    for ok in [true, false] {
        let mut rig = TaskRig::new(1, row())
            .unwrap()
            .double(OBSERVE, |_| unread(1))
            .double(WAKE, move |_| if ok { Ok(String::new()) } else { Err("down".into()) });
        rig.deliver("mail/reader-box", arrival(true)).unwrap();
        rig.advance(2_000).unwrap();
        assert_eq!(named(&rig, WAKE).len(), 1);
        rig.advance(10_999).unwrap();
        assert_eq!(named(&rig, WAKE).len(), 1);
        rig.advance(1).unwrap();
        assert_eq!(named(&rig, WAKE).len(), 2);
        assert_eq!(named(&rig, WAKE)[1].key, "mail.wake/reader-box/1");
    }
}

#[test_id(tvx904i)]
#[test]
fn a_wake_in_flight_in_the_journal_is_not_woken_again_and_a_waiting_look_resumes_its_chain() {
    let (stream, tick) = boot();
    let mut flying = TaskRig::new(1, row())
        .unwrap()
        .double(OBSERVE, |_| unread(1))
        .double(WAKE, |_| Ok(String::new()));
    let journaled = r#"{"due":{},"flying":{"reader-box":0}}"#;
    flying.deliver(stream, EventKind::new(JOURNALED_STATE, journaled)).unwrap();
    flying.tick(stream, tick.clone()).unwrap();
    flying.deliver("mail/reader-box", arrival(false)).unwrap();
    flying.advance(60_000).unwrap();
    assert!(flying.requested().is_empty(), "{:?}", flying.requested());

    let looks = Arc::new(AtomicUsize::new(0));
    let seen = looks.clone();
    let mut waiting = TaskRig::new(1, row())
        .unwrap()
        .double(OBSERVE, move |_| unread(usize::from(seen.fetch_add(1, Ordering::SeqCst) > 0)))
        .double(WAKE, |_| Ok(String::new()));
    let journaled = r#"{"due":{"reader-box":{"at_ms":5000,"attempt":2}},"flying":{}}"#;
    waiting.deliver(stream, EventKind::new(JOURNALED_STATE, journaled)).unwrap();
    waiting.tick(stream, tick).unwrap();
    assert!(named(&waiting, WAKE).is_empty(), "the boot look found nothing unread");
    waiting.advance(5_000).unwrap();
    let wakes = named(&waiting, WAKE);
    assert_eq!(wakes.len(), 1, "{:?}", waiting.requested());
    assert_eq!(wakes[0].key, "mail.wake/reader-box/2");
}
