//! `mail.wake` through the scheduler's own call path: its row as the host composes it, a
//! `mail.arrived` event delivered on a mailbox's stream, and the observe of the maildir answered
//! by a double that reports one unread message.

#[macro_use]
extern crate spira_test_id;

use std::collections::BTreeMap;
use std::path::Path;

use runtime::event::EventKind;
use runtime::taskrig::TaskRig;
use tasks_cockpit::mail_wake as mw;

struct Pins(BTreeMap<String, String>);

impl task_kernel::Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        Path::new("run")
    }
    fn queue_dir(&self) -> &Path {
        Path::new("queue")
    }
    fn repo_map(&self) -> &Path {
        Path::new("repos.json")
    }
    fn wiki(&self) -> &Path {
        Path::new("wiki")
    }
    fn observing(&self, _: &str) -> bool {
        false
    }
}

fn pins() -> Pins {
    Pins(
        [
            (mw::READERS_KEY, "reader-box=wake-the-reader --now"),
            (mw::MAIL_KEY, "maildirs"),
            (mw::SETTLE_KEY, "7"),
            (mw::SETTLE_EVENT_KEY, "2"),
            (mw::BACKOFF_KEY, "11 22"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect(),
    )
}

#[test_id(t9zcrqn)]
#[test]
fn an_arrival_for_a_mailbox_is_looked_at_after_its_settle_window_and_one_unread_message_asks_one_wake(
) {
    let mut rig = TaskRig::new(1, (mw::Row::<Pins, ()>::TASK.build)(&pins()))
        .expect("the row boots")
        .double(mw::OBSERVE, |_| {
            serde_json::to_string(&mw::Unread {
                count: 1,
                oldest_age_s: 3,
            })
            .map_err(|e| e.to_string())
        })
        .double(mw::WAKE, |_| Ok("sent".into()));
    let arrived = mw::Arrived {
        mailbox: "reader-box".into(),
        kind_event: false,
    };
    rig.deliver(
        "mail/reader-box",
        EventKind::new(mw::ARRIVED, &serde_json::to_string(&arrived).expect("json")),
    )
    .expect("the arrival is delivered");
    assert!(
        rig.requested().is_empty(),
        "the settle window has not ended"
    );
    rig.advance(7_000).expect("the settle window ends");
    let wakes: Vec<_> = rig
        .requested()
        .iter()
        .filter(|q| q.name == mw::WAKE)
        .collect();
    assert_eq!(wakes.len(), 1, "{:?}", rig.requested());
    let wake: mw::Wake = serde_json::from_str(&wakes[0].input).expect("a wake");
    assert_eq!(wake.mailbox, "reader-box");
    assert_eq!(&wake.argv[..2], ["wake-the-reader", "--now"]);
    assert_eq!(wakes[0].at, 7_000);
}
