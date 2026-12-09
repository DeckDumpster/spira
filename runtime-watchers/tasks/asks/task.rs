//! MOOT ASK: an open ask the store already settles, because an item on its `work-bead:` label
//! is over or a design page it names is approved. Closes nothing: whoever reads the line runs
//! its `resolve`, which closes an ask with or without an ask row, quoting what decided it.
//! Topic: a condition per (ask, fact), retained on `watch/asks/<ask id>-<hash of the fact>`
//! from the pass that first reads the fact until the ask is no longer open. A row holds what
//! fits one store column (`watch_topics::bounded`): pairs past that are counted as "and N more"
//! and each is named once closing earlier asks makes room.

mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use std::collections::BTreeSet;

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use task_kernel::watch_topics::{self, Standing, Watched};

pub const STREAM: &str = "watch.asks";
pub const TICK: EventKindTag = "asks.tick";
pub const STATE: EventKindTag = "asks.state";
pub const OBSERVE: &str = "asks.observe";
pub const NAME: &str = "asks";

const ROW_PARTS: &[Part] = &[Part::Field("watch")];

const DEADLINE_MS: u64 = 10_000;
const LINE_CHARS: usize = 170;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asks {
    pub interval_ms: u64,
}

/// `open` is the id of every open ask; `moot` is (ask id, fact) for each fact that settles one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub open: BTreeSet<String>,
    #[serde(default)]
    pub moot: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub watch: Watched,
}

fn moot_line(id: &str, fact: &str) -> String {
    // The command precedes the fact so that the cut can only shorten the fact.
    format!("MOOT ASK {id}: resolve {id} \"<what decided it>\" — {fact}")
        .chars()
        .take(LINE_CHARS)
        .collect()
}

/// What the topics hold after this pass, each condition's id being "<ask id> <fact>". One is
/// held while its ask is open, read again or not: a page unreadable for one pass would
/// otherwise end it and then say it twice.
fn standing(watch: &Watched, snap: &Snapshot) -> Vec<Standing> {
    let open = |id: &str| {
        id.split_once(' ')
            .is_some_and(|(ask, _)| snap.open.contains(ask))
    };
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| watch_topics::counted(h).is_none() && open(&h.id))
        .cloned()
        .collect();
    for (ask, fact) in &snap.moot {
        let id = format!("{ask} {fact}");
        if open(&id) && !held.iter().any(|h| h.id == id) {
            held.push(Standing {
                subject: format!("{ask}-{:016x}", fnv1a(fact)),
                line: moot_line(ask, fact),
                id,
            });
        }
    }
    held
}

impl Asks {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("asks/boot", STREAM, EventKind::new(TICK, ""))
    }
}

impl Handler for Asks {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if ev.kind.tag == TICK {
            return vec![
                Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    carry.watch.input(NAME),
                    DEADLINE_MS,
                )),
                Command::Timer {
                    at: ev.at + self.interval_ms,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED || !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let mut next = carry.clone();
        let change = next.watch.pass(NAME, standing(&carry.watch, &snap), ev.at);
        ctx.event().set("asks.held", next.watch.held.len() as u64);
        let mut cmds = vec![];
        if next != carry {
            cmds.push(Command::Emit(EventKind::new(
                STATE,
                &serde_json::to_string(&next).unwrap_or_default(),
            )));
        }
        cmds.extend(change.map(Command::Effect));
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn asks_snapshot(&self) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rigs::{self, *};
    use std::sync::{Arc, Mutex};

    fn row() -> Registration {
        Asks {
            interval_ms: 60_000,
        }
        .registration()
    }

    fn snap(open: &[&str], moot: &[(&str, &str)]) -> String {
        serde_json::to_string(&Snapshot {
            open: open.iter().map(|s| s.to_string()).collect(),
            moot: moot
                .iter()
                .map(|(a, f)| (a.to_string(), f.to_string()))
                .collect(),
        })
        .unwrap()
    }

    #[test_id(tl76ltm)]
    #[test]
    fn an_open_ask_with_a_settling_fact_is_held_with_the_resolve_command() {
        let world = snap(&["ask-1"], &[("ask-1", "sp-x is closed")]);
        let mut rig = watching(row(), OBSERVE, move || world.clone());
        tick(&mut rig, STREAM, TICK);
        let text = publishes(&rig)[0].to_string();
        assert!(text.contains("MOOT ASK ask-1: resolve ask-1"), "{text}");
        assert!(text.contains("sp-x is closed"), "{text}");
    }

    #[test_id(tc30hen)]
    #[test]
    fn a_fact_about_an_ask_that_is_not_open_is_ignored() {
        let world = snap(&["ask-2"], &[("ask-1", "sp-x is closed")]);
        let mut rig = watching(row(), OBSERVE, move || world.clone());
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    #[test_id(tn37ld7)]
    #[test]
    fn a_line_is_cut_in_the_fact_never_in_the_command() {
        let line = moot_line("ask-1", &"x".repeat(500));
        assert_eq!(line.chars().count(), LINE_CHARS);
        assert!(line.starts_with("MOOT ASK ask-1: resolve ask-1 \"<what decided it>\" — "));
    }

    #[test_id(tcamwel)]
    #[test]
    fn a_condition_stays_held_while_its_ask_is_open_though_the_fact_is_unreadable() {
        let seen = Arc::new(Mutex::new(0));
        let s = seen.clone();
        let mut rig = watching(row(), OBSERVE, move || {
            let mut n = s.lock().unwrap();
            *n += 1;
            if *n == 1 {
                snap(&["ask-1"], &[("ask-1", "f")])
            } else {
                snap(&["ask-1"], &[])
            }
        });
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        assert_eq!(publishes(&rig).len(), 1, "{:?}", publishes(&rig));
    }

    #[test_id(tuw4vc0)]
    #[test]
    fn the_condition_ends_when_its_ask_is_no_longer_open() {
        let seen = Arc::new(Mutex::new(0));
        let s = seen.clone();
        let mut rig = watching(row(), OBSERVE, move || {
            let mut n = s.lock().unwrap();
            *n += 1;
            if *n == 1 {
                snap(&["ask-1"], &[("ask-1", "f")])
            } else {
                snap(&[], &[])
            }
        });
        tick(&mut rig, STREAM, TICK);
        rig.advance(60_000).unwrap();
        let all = publishes(&rig);
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!(all[1]["clear"].as_array().map(Vec::len), Some(1));
    }

    #[test_id(tdgwk98)]
    #[test]
    fn each_tick_observes_and_rearms_one_interval_later() {
        let mut rig = watching(row(), OBSERVE, || snap(&[], &[]));
        tick(&mut rig, STREAM, TICK);
        rig.advance(59_999).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 1);
        rig.advance(1).unwrap();
        assert_eq!(rigs::asked(&rig, OBSERVE), 2);
    }

    #[test_id(tfreoci)]
    #[test]
    fn a_malformed_observe_answer_changes_nothing() {
        let mut rig = watching(row(), OBSERVE, || "not json".into());
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
        assert!(rig.journaled().iter().all(|e| e.kind.tag != STATE));
    }

    #[test_id(t2vxnwz)]
    #[test]
    fn a_failed_observe_changes_nothing() {
        let mut rig = TaskRig::new(1, row())
            .unwrap()
            .double(OBSERVE, |_| Err("boom".into()));
        tick(&mut rig, STREAM, TICK);
        assert!(publishes(&rig).is_empty());
    }

    use runtime::taskrig::TaskRig;
}
