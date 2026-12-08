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
use crate::watch_topics::{self, Standing, Watched};
use crate::world::EVENT_SEQ_SPAN;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn request(done: bool, drafts: usize, unfiled: usize) -> Request {
        Request {
            id: "sp-req".into(),
            title: "A request".into(),
            priority: 2,
            done,
            drafts,
            unfiled,
            steward: None,
        }
    }

    fn pass(
        carry: &Carry,
        requests: Vec<Request>,
        unreadable: &[&str],
    ) -> (Carry, Option<EffectSpec>) {
        let snap = Snapshot {
            through: Some(5),
            requests,
            unreadable: unreadable.iter().map(|s| s.to_string()).collect(),
        };
        decide(carry, &snap, 1_800_000_000_000)
    }

    fn only_standing(c: &Carry) -> &Standing {
        match c.watch.held.as_slice() {
            [s] => s,
            other => panic!("{other:?}"),
        }
    }

    #[test_id(tifwj7o)]
    #[test]
    fn a_request_with_no_verdict_by_the_passs_deadline_is_reported_overdue_and_stays_held() {
        let due_ms = 1_800_000_000_000;
        let mut r = request(true, 2, 2);
        r.steward = Some(Owed {
            pass: "sp-pass".into(),
            drafts: 2,
            due_ms,
        });
        let at = |carry: &Carry, now| {
            let snap = Snapshot {
                through: Some(5),
                requests: vec![r.clone()],
                unreadable: vec![],
            };
            decide(carry, &snap, now)
        };
        let (c, _) = at(&Carry::default(), due_ms - 1);
        let waiting = &only_standing(&c).line;
        assert!(
            waiting.contains("await the steward's verdict") && !waiting.contains("skuld-file.sh"),
            "{waiting}"
        );
        let (c, effect) = at(&c, due_ms);
        let overdue = &only_standing(&c).line;
        assert!(
            overdue.contains("OVERDUE") && overdue.contains("sp-pass"),
            "{overdue}"
        );
        assert!(effect.is_some(), "the change is published");
    }

    #[test_id(ttuu74a)]
    #[test]
    fn a_look_that_finds_a_verdict_still_owed_arms_a_wake_at_the_deadline() {
        let mut r = request(true, 1, 1);
        r.steward = Some(Owed {
            pass: "sp-pass".into(),
            drafts: 1,
            due_ms: 9_000,
        });
        let snap = Snapshot {
            through: Some(5),
            requests: vec![r],
            unreadable: vec![],
        };
        let mut view = Projection::default();
        let mut at = |id: &str, at: u64, kind: EventKind, cause: Option<&str>| {
            let ev = Event {
                id: EventId(id.into()),
                stream: StreamKey(STREAM.into()),
                kind,
                at,
                cause: cause.map(|c| EventId(c.into())),
                correlation: CorrelationId(id.into()),
            };
            view.push(&ev);
            (ev, view.clone())
        };
        let (tick, seen) = at("t", 1_000, EventKind::new(TICK, ""), None);
        let ctx = Ctx::new(0, 0);
        let [Command::Probe(observe), _] = &SkuldDrafts.handle(&ctx, &seen, &tick)[..] else {
            panic!("one look and the next tick")
        };
        let body = serde_json::json!({ "spec": observe, "deadline_at": 2 }).to_string();
        let (req, _) = at(
            "r",
            1_000,
            EventKind::new(EFFECT_REQUESTED, &body),
            Some("t"),
        );
        let (answer, seen) = at(
            "o",
            1_001,
            EventKind::new(EFFECT_SUCCEEDED, &serde_json::to_string(&snap).unwrap()),
            Some(&req.id.0),
        );
        let commands = SkuldDrafts.handle(&ctx, &seen, &answer);
        assert!(commands
            .iter()
            .any(|c| matches!(c, Command::Due { at: 9_000 })));
    }

    #[test_id(tnlnw4r)]
    #[test]
    fn a_done_request_with_unfiled_drafts_is_one_standing_condition_on_its_id() {
        let (c, effect) = pass(&Carry::default(), vec![request(true, 3, 3)], &[]);
        let s = only_standing(&c);
        assert_eq!((s.subject.as_str(), s.id.as_str()), ("sp-req", "sp-req"));
        assert!(
            s.line.contains("3 drafts, 3 unfiled") && s.line.contains("P2"),
            "{}",
            s.line
        );
        assert!(effect.is_some());
    }

    #[test_id(tlyqa8k)]
    #[test]
    fn a_filing_changes_the_condition_to_the_new_count() {
        let (c, _) = pass(&Carry::default(), vec![request(true, 3, 3)], &[]);
        let (c, effect) = pass(&c, vec![request(true, 3, 2)], &[]);
        assert!(only_standing(&c).line.contains("2 unfiled"));
        assert!(effect.is_some());
    }

    #[test_id(t6uqbfx)]
    #[test]
    fn the_condition_clears_once_no_draft_is_unfiled() {
        let (c, _) = pass(&Carry::default(), vec![request(true, 3, 1)], &[]);
        let (c, effect) = pass(&c, vec![request(true, 3, 0)], &[]);
        assert!(c.watch.held.is_empty() && c.watch.published.is_empty());
        assert!(effect.is_some(), "the clear is sent");
    }

    #[test_id(trhsct4)]
    #[test]
    fn a_done_request_with_no_drafts_raises_nothing() {
        let (c, effect) = pass(&Carry::default(), vec![request(true, 0, 0)], &[]);
        assert!(c.watch.held.is_empty() && effect.is_none());
    }

    #[test_id(te7cgju)]
    #[test]
    fn a_request_that_is_not_done_raises_nothing() {
        let (c, effect) = pass(&Carry::default(), vec![request(false, 2, 2)], &[]);
        assert!(c.watch.held.is_empty() && effect.is_none());
    }

    #[test_id(teqp3sc)]
    #[test]
    fn a_held_request_that_could_not_be_read_stays_held_with_its_line() {
        let (c, _) = pass(&Carry::default(), vec![request(true, 3, 3)], &[]);
        let before = only_standing(&c).line.clone();
        let (c, effect) = pass(&c, vec![], &["sp-req"]);
        assert_eq!(only_standing(&c).line, before);
        assert!(effect.is_none());
    }

    #[test_id(t5dvbyc)]
    #[test]
    fn a_request_that_could_not_be_read_is_asked_for_again_because_the_revision_does_not_move() {
        let carry = Carry {
            through: Some(3),
            ..Carry::default()
        };
        let (c, _) = pass(&carry, vec![], &["sp-new"]);
        assert_eq!(c.through, Some(3));
        let (c, _) = pass(&carry, vec![], &[]);
        assert_eq!(c.through, Some(5));
    }

    #[test_id(t2d655t)]
    #[test]
    fn a_second_identical_pass_says_nothing() {
        let (c, _) = pass(&Carry::default(), vec![request(true, 3, 3)], &[]);
        let (_, effect) = pass(&c, vec![request(true, 3, 3)], &[]);
        assert!(effect.is_none());
    }

    #[test_id(tist2lb)]
    #[test]
    fn a_title_naming_a_priority_does_not_set_the_level() {
        let mut r = request(true, 1, 1);
        r.title = "fix P0 outage".into();
        r.priority = 3;
        assert_eq!(spira_pub::report::level(&line(&r, 0)), "P3");
    }
}
