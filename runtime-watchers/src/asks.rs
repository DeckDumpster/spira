//! MOOT ASK: an open ask the store already settles, because an item on its `work-bead:` label
//! is over or a design page it names is approved. Closes nothing: whoever reads the line runs
//! its `resolve`, which closes an ask with or without an ask row, quoting what decided it.
//! Topic: a condition per (ask, fact), retained on `watch/asks/<ask id>-<hash of the fact>`
//! from the pass that first reads the fact until the ask is no longer open. A row holds what
//! fits one store column (`watch_topics::bounded`): pairs past that are counted as "and N more"
//! and each is named once closing earlier asks makes room.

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
