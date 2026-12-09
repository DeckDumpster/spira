//! SKULD DRAFTS: a Skuld request that is DONE and holds a draft neither filed nor declined is one
//! retained condition on `watch/skuld-drafts/<request>` until none is unfiled. Each tick asks the
//! store which records had an event since the carried revision; the decision over what it reads
//! is `decide`, which does no IO. The first pass takes the head as its baseline, so requests that
//! were DONE before it ran are not raised. While drafts wait on a steward the condition says so,
//! and says they are overdue once the pass's deadline is behind it.

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use task_kernel::watch_topics::{self, Standing, Watched};
use task_kernel::shape::EVENT_SEQ_SPAN;

pub const NAME: &str = "skuld-drafts";
pub const STREAM: &str = "watch.skuld-drafts";
pub const TICK: EventKindTag = "skuld-drafts.tick";
pub const STATE: EventKindTag = "skuld-drafts.state";
pub const OBSERVE: &str = "skuld-drafts.observe";
/// The shortest gap between passes.
pub const CADENCE_MS: u64 = 60_000;

const OBSERVE_DEADLINE_MS: u64 = 120_000;
const ROW_PARTS: &[Part] = &[Part::Field("through"), Part::Field("watch")];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkuldDrafts;

/// The store revision read through (`None` before the first pass) and what is held.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub through: Option<u64>,
    pub watch: Watched,
}

/// What the observe is asked: the revision, the requests already held, and what to say again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Asked {
    pub through: Option<u64>,
    pub held: Vec<String>,
    pub watch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub title: String,
    pub priority: u8,
    pub done: bool,
    pub drafts: usize,
    pub unfiled: usize,
    /// Set while a dispatched steward pass owes verdicts.
    #[serde(default)]
    pub steward: Option<Owed>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owed {
    pub pass: String,
    pub drafts: usize,
    pub due_ms: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Snapshot {
    pub through: Option<u64>,
    pub requests: Vec<Request>,
    /// Candidates whose read failed: a held one stays held.
    pub unreadable: Vec<String>,
}

/// The title as the line shows it: a bare priority word in it would be read as the line's level.
fn plain(title: &str) -> String {
    title
        .split_whitespace()
        .map(|w| {
            if matches!(w, "P0" | "P1" | "P2" | "P3") {
                "P-"
            } else {
                w
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn line(r: &Request, now_ms: u64) -> String {
    let (id, title, n) = (&r.id, plain(&r.title), r.priority);
    if let Some(owed) = &r.steward {
        let (waiting, pass) = (owed.drafts, &owed.pass);
        return if now_ms >= owed.due_ms {
            format!("Skuld request {id} \"{title}\" P{n} — OVERDUE: no steward verdict on {waiting} draft(s) by the pass's deadline (pass {pass}); they stay unfileable")
        } else {
            format!("Skuld request {id} \"{title}\" P{n} — {waiting} draft(s) await the steward's verdict (pass {pass}); file after it")
        };
    }
    format!(
        "Skuld request {id} \"{title}\" P{n} — {} drafts, {} unfiled — file: skuld-file.sh {id} {n}; decline one: bead.sh decline-draft --request {id} --title \"<title>\" --reason \"<why>\"",
        r.drafts, r.unfiled
    )
}

/// The carry after `snap` and the effect that takes the broker there, if anything changed.
pub fn decide(carry: &Carry, snap: &Snapshot, now_ms: u64) -> (Carry, Option<EffectSpec>) {
    let mut next = carry.clone();
    let unheld_unread = snap
        .unreadable
        .iter()
        .any(|id| carry.watch.find(id, id).is_none());
    if snap.through >= next.through && !unheld_unread {
        next.through = snap.through.or(next.through);
    }
    let mut held: Vec<Standing> = snap
        .requests
        .iter()
        .filter(|r| r.done && r.unfiled > 0)
        .map(|r| Standing {
            id: r.id.clone(),
            subject: r.id.clone(),
            line: line(r, now_ms),
        })
        .collect();
    held.extend(
        snap.unreadable
            .iter()
            .filter_map(|id| carry.watch.find(id, id).cloned()),
    );
    let effect = next.watch.pass(NAME, held, now_ms);
    (next, effect)
}

impl SkuldDrafts {
    pub fn registration(self) -> Registration {
        Registration::new(NAME, self).with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("skuld-drafts/boot", STREAM, EventKind::new(TICK, ""))
    }

    fn retry(ev: &Event) -> Command {
        Command::Due {
            at: ev.at + CADENCE_MS,
        }
    }

    /// A pass that advanced a whole slice may still be behind the head, and a quiet store sends no change to wake the row.
    fn catch_up(from: &Carry, to: &Carry, ev: &Event) -> Option<Command> {
        let full = from.through.map(|t| t.saturating_add(EVENT_SEQ_SPAN));
        (full.is_some() && to.through == full).then(|| Command::Due {
            at: ev.at + CADENCE_MS,
        })
    }
}

impl Handler for SkuldDrafts {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry = carried::<Carry>(view, &ev.stream, STATE);
        if ev.kind.tag == TICK {
            let asked = Asked {
                through: carry.through,
                held: carry.watch.held.iter().map(|h| h.id.clone()).collect(),
                watch: carry.watch.input(NAME),
            };
            return vec![
                Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    serde_json::to_string(&asked).unwrap_or_default(),
                    OBSERVE_DEADLINE_MS,
                )),
                Command::Timer {
                    at: ev.at + CADENCE_MS,
                    kind: EventKind::new(TICK, ""),
                },
            ];
        }
        if ev.kind.tag == EFFECT_TIMED_OUT {
            if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
                return vec![Command::Effect(again)];
            }
        }
        if !answers_observe(view, ev, OBSERVE) {
            return vec![];
        }
        if ev.kind.tag != EFFECT_SUCCEEDED {
            return vec![Self::retry(ev)];
        }
        let Ok(snap) = serde_json::from_str::<Snapshot>(&ev.kind.body) else {
            return vec![];
        };
        let (next, effect) = decide(&carry, &snap, ev.at);
        ctx.event()
            .set("skuld_drafts.held", next.watch.held.len() as u64);
        // A steward that never runs changes nothing in the store, so the deadline is its own wake.
        let due = snap
            .requests
            .iter()
            .filter_map(|r| r.steward.as_ref())
            .map(|o| o.due_ms)
            .filter(|at| *at > ev.at)
            .min()
            .map(|at| Command::Due { at });
        if next == carry {
            return due.into_iter().collect();
        }
        let state = EventKind::new(STATE, &serde_json::to_string(&next).unwrap_or_default());
        // Only a pass that moved the conditions, or the baseline, is journaled: any other write here would move the head the next read sees, and never stop.
        let kept = if carry.through.is_none() || next.watch != carry.watch {
            Command::Emit(state)
        } else {
            Command::Note(state)
        };
        std::iter::once(kept)
            .chain(effect.map(Command::Effect))
            .chain(Self::catch_up(&carry, &next, ev))
            .chain(due)
            .collect()
    }
}
