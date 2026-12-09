//! BRAIN DIRTY on the scheduler: `decide-brain-dirty` decides; this wires it to the journal. The
//! wiki checkout's dirty paths are read by the source program that hosts the disk and git, which
//! the scheduler asks with the `READ` message each time the row wakes.
//! Topic: a condition, retained on `watch/brain-dirty/all` while any path is over the limit.

pub mod config;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

pub use decide_brain_dirty::{BrainDirty, Carry, NAME};

pub const STREAM: &str = "watch.brain-dirty";
pub const TICK: EventKindTag = "brain-dirty.tick";
pub const STATE: EventKindTag = "brain-dirty.state";
/// The source program that reads the wiki checkout.
pub const PROGRAM: &str = "source-disk";
/// The message that asks it for the wiki's dirty paths: `<program>.<fact>`.
pub const READ: &str = "source-disk.wiki.dirty";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

pub fn registration(row: BrainDirty) -> Registration {
    let asks: Vec<_> = decider::Decider::declares(&row)
        .iter()
        .filter(|a| a.published().is_none())
        .copied()
        .collect();
    Registration::new(
        NAME,
        Decides::new(
            row,
            Wiring {
                stream: STREAM,
                wake: TICK,
                state: STATE,
                source: Some(PROGRAM),
            },
        ),
    )
    .with_facts(&asks)
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("brain-dirty/boot", STREAM, EventKind::new(TICK, ""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::*;
    use runtime::taskrig::TaskRig;

    fn row() -> Registration {
        registration(BrainDirty {
            interval_ms: 60_000,
            age_secs: 600,
        })
    }

    #[test_id(tr4m8cv)]
    #[test]
    fn the_message_the_row_sends_is_the_one_the_program_declares_it_publishes() {
        assert_eq!(
            READ,
            runtime::programs::effect_name(source_disk::NAME, decider::WIKI_DIRTY)
        );
        assert_eq!(PROGRAM, source_disk::NAME);
    }

    #[test_id(tk2n7pa)]
    #[test]
    fn a_wake_sends_one_message_and_the_snapshot_it_is_answered_with_is_held() {
        let snap = decider::Wiki {
            wiki: "wiki".into(),
            not_repo: false,
            dirty: vec![("old.md".into(), 0), ("new.md".into(), 1190)],
        };
        let mut rig = watching(row(), READ, move || serde_json::to_string(&snap).unwrap());
        rig.advance(1_200_000).unwrap();
        tick(&mut rig, STREAM, TICK);
        assert_eq!(asked(&rig, READ), 1);
        let subjects = set_subjects(&rig);
        assert_eq!(subjects, ["all"], "{:?}", publishes(&rig));
        assert!(publishes(&rig)[0].to_string().contains("old.md"));
        assert!(!publishes(&rig)[0].to_string().contains("new.md"));
    }

    #[test_id(tx9d3we)]
    #[test]
    fn a_message_that_failed_holds_nothing_and_the_row_asks_again_at_its_next_tick() {
        let mut rig = TaskRig::new(1, row())
            .expect("rig boots")
            .double(READ, |_| Err("source-disk exited: exit status: 3".into()))
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
        rig.advance(60_000).unwrap();
        assert_eq!(asked(&rig, READ), 2);
    }

    #[test_id(tm7h4yz)]
    #[test]
    fn a_message_open_at_a_restart_reaches_the_row_as_lost_at_restart_and_the_row_asks_again() {
        let mut rig = TaskRig::new(1, row())
            .expect("rig boots")
            .hanging(READ)
            .double(task_kernel::answers::WATCH_PUBLISH, |_| Ok(String::new()));
        tick(&mut rig, STREAM, TICK);
        assert_eq!(asked(&rig, READ), 1);
        rig.reopen(row()).unwrap();
        rig.run_until_idle().unwrap();
        let lost = rig
            .journaled()
            .into_iter()
            .filter(|e| {
                e.kind.tag == EFFECT_TIMED_OUT && e.kind.body == runtime::engine::LOST_AT_RESTART
            })
            .count();
        assert_eq!(lost, 1);
        rig.advance(60_000).unwrap();
        assert!(asked(&rig, READ) >= 2, "the row's next wake asks again");
    }
}
