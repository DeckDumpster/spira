//! SKULD DRAFTS: a Skuld request that is DONE and holds a draft neither filed nor declined is one
//! retained condition on `watch/skuld-drafts/<request>` until none is unfiled. Each tick asks the
//! store which records had an event since the carried revision; the decision over what it reads
//! is `decide`, which does no IO. The first pass takes the head as its baseline, so requests that
//! were DONE before it ran are not raised. While drafts wait on a steward the condition says so,
//! and says they are overdue once the pass's deadline is behind it.

mod reads;
mod row;
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use serde::{Deserialize, Serialize};

use super::{answers_observe, carried};
use task_kernel::shape::EVENT_SEQ_SPAN;
use task_kernel::watch_topics::{self, Standing, Watched};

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
    use crate::scene::*;
    use task_kernel::answers::WATCH_PUBLISH;

    fn req(id: &str, done: bool, unfiled: usize) -> Request {
        Request {
            id: id.into(),
            title: "Plan P1 work".into(),
            priority: 2,
            done,
            drafts: 3,
            unfiled,
            steward: None,
        }
    }

    fn snap(through: Option<u64>, requests: Vec<Request>) -> Snapshot {
        Snapshot {
            through,
            requests,
            unreadable: vec![],
        }
    }

    fn body(s: &Snapshot) -> String {
        serde_json::to_string(s).unwrap()
    }

    fn observe_spec() -> EffectSpec {
        EffectSpec::probe(OBSERVE, "", OBSERVE_DEADLINE_MS)
    }

    fn carry_json(c: &Carry) -> String {
        serde_json::to_string(c).unwrap()
    }

    fn held_carry(through: Option<u64>, ids: &[&str]) -> Carry {
        let (carry, _) = decide(
            &Carry {
                through,
                ..Carry::default()
            },
            &snap(through, ids.iter().map(|i| req(i, true, 1)).collect()),
            0,
        );
        carry
    }

    #[test_id(tabf5yt)]
    #[test]
    fn a_tick_asks_with_the_revision_and_the_held_ids_and_rearms_a_cadence_later() {
        let carry = held_carry(Some(40), &["r1"]);
        let mut s = Scene::on(STREAM).carrying(STATE, &carry_json(&carry));
        let tick = s.hear(TICK, "", 7_000);
        let cmds = s.handle(&SkuldDrafts, &tick);
        let asked: Asked = serde_json::from_str(&probes(&cmds)[0].input).unwrap();
        assert_eq!(
            (asked.through, asked.held),
            (Some(40), vec!["r1".to_string()])
        );
        assert_eq!(timers(&cmds), vec![(7_000 + CADENCE_MS, TICK.to_string())]);
    }

    #[test_id(tjcxp4s)]
    #[test]
    fn the_first_pass_journals_the_baseline_and_holds_each_done_request_with_unfiled_drafts() {
        let mut s = Scene::on(STREAM);
        let world = snap(
            Some(100),
            vec![req("a", true, 2), req("b", false, 2), req("c", true, 0)],
        );
        let done = s.outcome(&observe_spec(), EFFECT_SUCCEEDED, &body(&world), 9_000);
        let cmds = s.handle(&SkuldDrafts, &done);
        let state: Carry = serde_json::from_str(&emits(&cmds)[0].body).unwrap();
        assert_eq!(state.through, Some(100));
        let held: Vec<_> = state.watch.held.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(held, vec!["a"]);
        assert_eq!(effects(&cmds)[0].name, WATCH_PUBLISH);
    }

    #[test_id(t2io8l6)]
    #[test]
    fn a_pass_that_changes_no_condition_notes_the_revision_in_memory_without_publishing() {
        let carry = held_carry(Some(40), &["a"]);
        let mut s = Scene::on(STREAM).carrying(STATE, &carry_json(&carry));
        let world = snap(Some(55), vec![req("a", true, 1)]);
        let done = s.outcome(&observe_spec(), EFFECT_SUCCEEDED, &body(&world), 9_000);
        let cmds = s.handle(&SkuldDrafts, &done);
        assert!(emits(&cmds).is_empty() && effects(&cmds).is_empty());
        let noted: Carry = serde_json::from_str(&notes(&cmds)[0].body).unwrap();
        assert_eq!(noted.through, Some(55));
    }

    #[test_id(tnvt6cg)]
    #[test]
    fn a_pass_that_finds_nothing_new_asks_for_nothing() {
        let carry = held_carry(Some(40), &["a"]);
        let mut s = Scene::on(STREAM).carrying(STATE, &carry_json(&carry));
        let world = snap(Some(40), vec![req("a", true, 1)]);
        let done = s.outcome(&observe_spec(), EFFECT_SUCCEEDED, &body(&world), 9_000);
        assert!(s.handle(&SkuldDrafts, &done).is_empty());
    }

    #[test_id(tk4gbgg)]
    #[test]
    fn a_filed_request_is_released_and_the_condition_cleared() {
        let carry = held_carry(Some(40), &["a"]);
        let mut s = Scene::on(STREAM).carrying(STATE, &carry_json(&carry));
        let world = snap(Some(60), vec![req("a", true, 0)]);
        let done = s.outcome(&observe_spec(), EFFECT_SUCCEEDED, &body(&world), 9_000);
        let cmds = s.handle(&SkuldDrafts, &done);
        let state: Carry = serde_json::from_str(&emits(&cmds)[0].body).unwrap();
        assert!(state.watch.held.is_empty());
        assert_eq!(effects(&cmds)[0].name, WATCH_PUBLISH);
    }

    #[test_id(tv4f560)]
    #[test]
    fn a_pass_that_filled_a_slice_asks_to_run_again_a_cadence_later() {
        let carry = held_carry(Some(40), &[]);
        let mut s = Scene::on(STREAM).carrying(STATE, &carry_json(&carry));
        let to = 40 + task_kernel::shape::EVENT_SEQ_SPAN;
        let done = s.outcome(
            &observe_spec(),
            EFFECT_SUCCEEDED,
            &body(&snap(Some(to), vec![])),
            9_000,
        );
        assert_eq!(
            dues(&s.handle(&SkuldDrafts, &done)),
            vec![9_000 + CADENCE_MS]
        );
    }

    #[test_id(ta6hx4r)]
    #[test]
    fn an_observe_that_failed_or_timed_out_is_asked_again_a_cadence_later() {
        for tag in [EFFECT_FAILED, EFFECT_TIMED_OUT] {
            let mut s = Scene::on(STREAM);
            let done = s.outcome(&observe_spec(), tag, "down", 4_000);
            assert_eq!(
                dues(&s.handle(&SkuldDrafts, &done)),
                vec![4_000 + CADENCE_MS],
                "{tag}"
            );
        }
    }

    #[test_id(t7o5ri0)]
    #[test]
    fn an_observe_answered_with_junk_is_ignored() {
        let mut s = Scene::on(STREAM);
        let done = s.outcome(&observe_spec(), EFFECT_SUCCEEDED, "{not", 4_000);
        assert!(s.handle(&SkuldDrafts, &done).is_empty());
    }

    #[test_id(taxfgoi)]
    #[test]
    fn a_steward_deadline_in_the_future_is_its_own_wake_and_the_earliest_one_wins() {
        let owed = |due| Request {
            steward: Some(Owed {
                pass: "p".into(),
                drafts: 2,
                due_ms: due,
            }),
            ..req(&format!("r{due}"), true, 1)
        };
        let world = snap(Some(5), vec![owed(90_000), owed(50_000), owed(1_000)]);
        let mut s = Scene::on(STREAM);
        let done = s.outcome(&observe_spec(), EFFECT_SUCCEEDED, &body(&world), 10_000);
        assert_eq!(dues(&s.handle(&SkuldDrafts, &done)), vec![50_000]);
    }

    #[test_id(t9r5z3a)]
    #[test]
    fn a_line_says_drafts_await_the_steward_until_the_deadline_and_overdue_after_it() {
        let owed = Request {
            steward: Some(Owed {
                pass: "p9".into(),
                drafts: 2,
                due_ms: 5_000,
            }),
            ..req("r", true, 1)
        };
        let world = snap(Some(1), vec![owed]);
        let before = decide(&Carry::default(), &world, 4_999).0;
        let after = decide(&Carry::default(), &world, 5_000).0;
        assert!(before.watch.held[0]
            .line
            .contains("await the steward's verdict (pass p9)"));
        assert!(after.watch.held[0].line.contains("OVERDUE"));
    }

    #[test_id(t2k5dhs)]
    #[test]
    fn a_title_word_that_reads_as_a_level_is_blunted_in_the_line() {
        let carry = decide(
            &Carry::default(),
            &snap(Some(1), vec![req("r", true, 1)]),
            0,
        )
        .0;
        let line = &carry.watch.held[0].line;
        assert!(line.contains("\"Plan P- work\""), "{line}");
        assert!(line.contains("file: skuld-file.sh r 2"), "{line}");
    }

    #[test_id(tuik3cm)]
    #[test]
    fn an_unreadable_candidate_that_is_held_stays_held() {
        let carry = held_carry(Some(1), &["a"]);
        let world = Snapshot {
            through: Some(9),
            requests: vec![],
            unreadable: vec!["a".into()],
        };
        let (next, _) = decide(&carry, &world, 0);
        assert_eq!(next.watch.held.len(), 1);
        assert_eq!(next.through, Some(9));
    }

    #[test_id(tijq4qf)]
    #[test]
    fn an_unreadable_candidate_not_held_keeps_the_revision_from_moving_past_it() {
        let carry = held_carry(Some(1), &[]);
        let world = Snapshot {
            through: Some(9),
            requests: vec![],
            unreadable: vec!["z".into()],
        };
        let (next, effect) = decide(&carry, &world, 0);
        assert_eq!(next.through, Some(1));
        assert!(effect.is_none() && next.watch.held.is_empty());
    }

    #[test_id(tyfurnb)]
    #[test]
    fn the_revision_never_moves_back_and_a_missing_one_keeps_the_carried() {
        let carry = held_carry(Some(50), &[]);
        assert_eq!(
            decide(&carry, &snap(Some(10), vec![]), 0).0.through,
            Some(50)
        );
        assert_eq!(decide(&carry, &snap(None, vec![]), 0).0.through, Some(50));
    }

    #[test_id(tnpearu)]
    #[test]
    fn a_publish_lost_at_a_restart_is_said_again_when_still_owed() {
        let (carry, publish) = decide(
            &Carry::default(),
            &snap(Some(1), vec![req("a", true, 1)]),
            0,
        );
        let lost = publish.unwrap();
        let mut s = Scene::on(STREAM).carrying(STATE, &carry_json(&carry));
        let done = s.outcome(
            &lost,
            EFFECT_TIMED_OUT,
            runtime::engine::LOST_AT_RESTART,
            2_000,
        );
        let cmds = s.handle(&SkuldDrafts, &done);
        assert_eq!(effects(&cmds)[0].name, WATCH_PUBLISH);
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn skuld_drafts_snapshot(&self, input: &str) -> Result<String, String>;
}
