//! CLAIMS: each live item at or past its Nth builder claim, with how each kept earlier builder
//! session ended, held on `watch/claim-count/<id>`. It only reports; the count and the end
//! reasons are the lifecycle row's, handed over as the live list.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use conditions::{resend, settle, Change, Published};
use decider::{
    Ask, Asked, Decider, Decision, Effect, Event, Facts, Input, LiveItem, Outcome, PUBLISH,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "claim-count";
/// How many session ends a row keeps (`lifecycle::bead::SESSION_ENDS_KEPT`).
const ENDS_KEPT: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimCount {
    pub interval_ms: u64,
    pub every: u32,
}

/// Carried between turns: what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub published: Published,
}

fn end_text(e: &serde_json::Value) -> String {
    let text = |k: &str| {
        e[k].as_str()
            .map(str::to_string)
            .or_else(|| e[k].as_u64().map(|n| n.to_string()))
    };
    format!(
        "#{} {} -> {}",
        text("claim").unwrap_or_else(|| "?".into()),
        text("left").unwrap_or_else(|| "?".into()),
        text("back").unwrap_or_else(|| "-".into())
    )
}

fn line(item: &LiveItem) -> String {
    let ends: Vec<String> = item.session_ends.iter().map(end_text).collect();
    let cut = if item.builder_claims.saturating_sub(1) > ENDS_KEPT {
        " (newest 8 kept)"
    } else {
        ""
    };
    format!(
        "CLAIMS {}: claimed by a builder {} times and not landed; earlier sessions: {}{cut}",
        item.id,
        item.builder_claims,
        ends.join("; ")
    )
}

impl ClaimCount {
    fn pass(&self, carry: &Carry, facts: &Facts, now_ms: u64) -> (Carry, Option<Change>) {
        let over = facts
            .live
            .iter()
            .filter(|i| i.builder_claims >= self.every.max(1));
        let (published, change) = settle(
            NAME,
            &carry.published,
            over.map(|i| (i.id.clone(), line(i))).collect(),
            now_ms,
        );
        (Carry { published }, change)
    }

    fn lost_publish(&self, asked: &Asked, carry: &Carry) -> Option<Change> {
        let lost: Change = serde_json::from_str(&asked.input).ok()?;
        resend(&lost, &carry.published)
    }
}

impl Decider for ClaimCount {
    type State = Carry;

    fn declares(&self) -> &[Ask] {
        &[Ask::LiveLifecycle]
    }

    fn decide(&self, input: &Input<'_, Carry>) -> Decision<Carry> {
        let next_wake = input.now_ms + self.interval_ms;
        let (carry, change, next_wake_ms) = match input.event {
            Event::Woke => match input.facts {
                Ok(facts) => {
                    let (carry, change) = self.pass(input.carried, facts, input.now_ms);
                    (carry, change, Some(next_wake))
                }
                Err(_) => (input.carried.clone(), None, Some(next_wake)),
            },
            Event::Answered {
                asked,
                outcome:
                    Outcome::TimedOut {
                        lost_at_restart: true,
                    },
            } if asked.name == PUBLISH => (
                input.carried.clone(),
                self.lost_publish(asked, input.carried),
                None,
            ),
            Event::Answered { .. } => (input.carried.clone(), None, None),
        };
        Decision {
            effects: change.map(Effect::Publish).into_iter().collect(),
            carry,
            next_wake_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVERY: u32 = 4;
    const INTERVAL_MS: u64 = 61_000;

    fn item(id: &str, claims: u32) -> LiveItem {
        LiveItem {
            id: id.into(),
            builder_claims: claims,
            session_ends: vec![serde_json::json!({"claim": 1, "left": "done", "back": "queue"})],
        }
    }

    fn decider(every: u32) -> ClaimCount {
        ClaimCount {
            interval_ms: INTERVAL_MS,
            every,
        }
    }

    fn turn(every: u32, live: Vec<LiveItem>, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        decider(every).decide(&Input {
            event: &Event::Woke,
            now_ms,
            facts: Ok(&Facts {
                live,
                ..Default::default()
            }),
            carried,
        })
    }

    fn published(d: &Decision<Carry>) -> Change {
        match d.effects.as_slice() {
            [Effect::Publish(change)] => change.clone(),
            other => panic!("expected one publish, got {other:?}"),
        }
    }

    #[test_id(t5k2v8c)]
    #[test]
    fn only_items_at_or_past_the_threshold_are_held() {
        let d = turn(
            EVERY,
            vec![item("sp-a", 3), item("sp-b", 4), item("sp-c", 7)],
            &Carry::default(),
            1_000,
        );
        let change = published(&d);
        assert_eq!(change.prefix, "watch/claim-count");
        assert_eq!(change.set.keys().collect::<Vec<_>>(), ["sp-b", "sp-c"]);
        assert!(change.set["sp-b"]
            .text
            .contains("CLAIMS sp-b: claimed by a builder 4 times"));
        assert_eq!(d.carry.published.len(), 2);
    }

    #[test_id(tw3h9mx)]
    #[test]
    fn a_line_names_each_earlier_session_end() {
        let mut two = item("sp-b", 4);
        two.session_ends
            .push(serde_json::json!({"claim": "2", "left": "stalled"}));
        let d = turn(EVERY, vec![two], &Carry::default(), 1_000);
        assert!(
            published(&d).set["sp-b"]
                .text
                .ends_with("earlier sessions: #1 done -> queue; #2 stalled -> -"),
            "{:?}",
            d.carry
        );
    }

    #[test_id(tb6y1qe)]
    #[test]
    fn a_line_says_when_older_ends_were_cut() {
        let text = |claims| {
            let d = turn(EVERY, vec![item("sp-b", claims)], &Carry::default(), 1_000);
            published(&d).set["sp-b"].text.clone()
        };
        assert!(text(10).ends_with("(newest 8 kept)"));
        assert!(!text(9).contains("newest 8"));
    }

    #[test_id(tj7p4ar)]
    #[test]
    fn an_item_that_lands_clears_its_topic() {
        let held = turn(EVERY, vec![item("sp-b", 5)], &Carry::default(), 1_000);
        assert_eq!(published(&held).set.len(), 1);
        let landed = turn(EVERY, vec![], &held.carry, 2_000);
        assert_eq!(published(&landed).clear, ["sp-b"]);
        assert!(landed.carry.published.is_empty());
    }

    #[test_id(tn2d8zs)]
    #[test]
    fn an_unchanged_world_is_not_published_again() {
        let first = turn(EVERY, vec![item("sp-b", 5)], &Carry::default(), 1_000);
        assert_eq!(first.effects.len(), 1);
        let again = turn(EVERY, vec![item("sp-b", 5)], &first.carry, 62_000);
        assert!(again.effects.is_empty());
        assert_eq!(again.carry, first.carry);
    }

    #[test_id(ta9c5fu)]
    #[test]
    fn a_threshold_of_zero_is_read_as_one() {
        let d = turn(
            0,
            vec![item("sp-b", 1), item("sp-z", 0)],
            &Carry::default(),
            1_000,
        );
        assert_eq!(published(&d).set.keys().collect::<Vec<_>>(), ["sp-b"]);
    }

    #[test_id(tr4e7gj)]
    #[test]
    fn the_next_wake_is_one_interval_after_the_time_it_was_given() {
        let d = turn(EVERY, vec![], &Carry::default(), 5_000);
        assert_eq!(d.next_wake_ms, Some(5_000 + INTERVAL_MS));
    }

    #[test_id(tm1x6hb)]
    #[test]
    fn facts_the_scheduler_could_not_fetch_leave_what_is_held_and_wake_again() {
        let held = turn(EVERY, vec![item("sp-b", 5)], &Carry::default(), 1_000);
        let d = decider(EVERY).decide(&Input {
            event: &Event::Woke,
            now_ms: 9_000,
            facts: Err("store unavailable"),
            carried: &held.carry,
        });
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, held.carry);
        assert_eq!(d.next_wake_ms, Some(9_000 + INTERVAL_MS));
    }

    #[test_id(tq8v3ky)]
    #[test]
    fn a_publish_lost_with_a_stopping_process_is_said_again_for_what_is_still_held() {
        let held = turn(EVERY, vec![item("sp-b", 5)], &Carry::default(), 1_000);
        let lost = published(&held);
        let answer = |outcome| {
            decider(EVERY).decide(&Input {
                event: &Event::Answered {
                    asked: Asked {
                        name: PUBLISH.into(),
                        input: serde_json::to_string(&lost).unwrap(),
                    },
                    outcome,
                },
                now_ms: 3_000,
                facts: Ok(&Facts::default()),
                carried: &held.carry,
            })
        };
        let said = answer(Outcome::TimedOut {
            lost_at_restart: true,
        });
        assert_eq!(published(&said).set, lost.set);
        assert_eq!(said.next_wake_ms, None);
        assert!(answer(Outcome::TimedOut {
            lost_at_restart: false
        })
        .effects
        .is_empty());
        assert!(answer(Outcome::Succeeded(String::new())).effects.is_empty());
    }
}
