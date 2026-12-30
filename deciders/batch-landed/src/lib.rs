//! BATCH LANDED: a GREEN batch whose head is already on its repository's landing ref is LANDED.
//! The batches arrive as a store read; `source-reconciler` says which heads are on their landing
//! refs; the landing is a store call made under the reconciler's name, one batch a turn.

use decider::{Arg, Ask, Decider, Decision, Effect, Input, Request, Row, Values};
use serde_json::Value;

use crate::host_wire::{self as host, Carry, HostRow, Judged};
use crate::reconciler_wire::{self as wire, AncestryAsk, AncestrySeen, Batch};
use crate::row_hysteresis::{self as hysteresis, Limits, CALL_DEADLINE_MS};

pub const NAME: &str = "batch-landed";
const BATCHES: &str = "batches";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "batches",
        verb: "land-batch",
        frees: false,
    },
    read: wire::ANCESTRY_READ,
    steps: true,
};

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                BATCHES,
                ["list", "--batches", "--window", "1"]
                    .map(Arg::text)
                    .to_vec(),
            )],
        }
    }
}

/// The GREEN batches with a head, or none when the list is not one.
fn green(printed: &str) -> Option<Vec<Batch>> {
    let v: Value = serde_json::from_str(printed.trim()).ok()?;
    let text = |b: &Value, k: &str| match b.get(k) {
        Some(Value::String(s)) => Some(s.clone()),
        Some(n @ Value::Number(_)) => Some(n.to_string()),
        _ => None,
    };
    Some(
        v.as_array()?
            .iter()
            .filter(|b| b.get("state").and_then(Value::as_str) == Some("GREEN"))
            .filter_map(|b| {
                Some(Batch {
                    id: text(b, "batch_id")?,
                    repo: text(b, "repo")?,
                    version: text(b, "version")?,
                    head: text(b, "head")?,
                })
            })
            .filter(|b| !b.head.is_empty())
            .collect(),
    )
}

fn ask(input: &Input<'_, Carry, Limits>) -> AncestryAsk {
    let unreadable = || "spira-lc list --batches gave no readable answer".to_string();
    match input
        .facts
        .ok()
        .and_then(|f| f.read(BATCHES).ok())
        .map(green)
    {
        Some(Some(batches)) => AncestryAsk {
            batches,
            unread: None,
        },
        _ => AncestryAsk {
            batches: vec![],
            unread: Some(unreadable()),
        },
    }
}

fn land(b: &Batch, now: u64) -> Effect {
    Effect::Request(Request::store_call(
        &format!("{NAME}:{now}:0"),
        &[
            "land",
            &b.id,
            "--expect",
            "GREEN",
            "--version",
            &b.version,
            "--actor",
            wire::ACTOR,
            "--sha",
            &b.head,
        ],
        CALL_DEADLINE_MS,
    ))
}

fn judge(body: &str, now: u64) -> Result<Judged, String> {
    let seen: AncestrySeen = serde_json::from_str(body)
        .map_err(|e| format!("{}: unreadable: {e}", wire::ANCESTRY_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    if let Some(why) = seen.unread {
        return Err(why);
    }
    let (mut gap, mut unreadable, mut first, mut owed) = (0.0, None, None, vec![]);
    for b in &seen.batches {
        match b.on_ref {
            Some(true) => {
                gap += 1.0;
                owed.push(format!("{} in {}", b.batch.id, b.batch.repo));
                first.get_or_insert(&b.batch);
            }
            Some(false) => {}
            None => {
                unreadable.get_or_insert(format!(
                    "cannot compare {} with {} in {}",
                    b.batch.head, b.landref, b.batch.repo
                ));
            }
        }
    }
    let what = if owed.is_empty() {
        String::new()
    } else {
        format!(
            "GREEN batches on their landing ref but not LANDED: {}",
            hysteresis::named(&owed)
        )
    };
    let steps = first.map(|b| land(b, now)).into_iter().collect();
    Ok(Judged::of(gap, unreadable, steps).saying(what))
}

impl Decider for Decide {
    type State = Carry;
    type Config = Limits;

    fn period_ms(config: &Limits) -> u64 {
        config.backstop_ms
    }
    const ROWS: &'static [Row] = &[];

    fn configure(values: &Values) -> Result<Limits, String> {
        Limits::configure(values)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Limits>) -> Decision<Carry> {
        host::turn(&ROW, input, input.config, &ask(input), |body| {
            judge(body, input.now_ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use decider::{Event, Facts};
    use serde_json::json;

    use super::*;
    use crate::host_wire::fixture::*;
    use crate::reconciler_wire::BatchSeen;
    use crate::row_hysteresis::fixture::{calls, limits, values, BACKSTOP_MS, GRACE_MS, HANDOFF};

    fn batch(id: &str) -> Batch {
        Batch {
            id: id.into(),
            repo: "r".into(),
            version: "4".into(),
            head: format!("{id}-head"),
        }
    }

    fn seen(on_ref: &[(&str, Option<bool>)]) -> AncestrySeen {
        AncestrySeen {
            batches: on_ref
                .iter()
                .map(|(id, on)| BatchSeen {
                    batch: batch(id),
                    landref: "local/main".into(),
                    on_ref: *on,
                })
                .collect(),
            ..AncestrySeen::default()
        }
    }

    fn turn(s: &AncestrySeen) -> Decision<Carry> {
        looked(
            &Decide::default(),
            &limits(),
            1_000,
            &Carry::default(),
            &answered(wire::ANCESTRY_READ, s),
        )
    }

    fn lands(d: &Decision<Carry>) -> Vec<Vec<String>> {
        calls(&d.effects)
            .into_iter()
            .filter(|a| a[0] == "land")
            .collect()
    }

    fn woke_with(printed: Result<&str, &str>) -> Decision<Carry> {
        let facts = Facts {
            reads: printed
                .ok()
                .map(|p| (BATCHES.to_string(), p.to_string()))
                .into_iter()
                .collect(),
            ..Facts::default()
        };
        Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: 5_000,
            facts: printed.map(|_| &facts),
            delivered: &[],
            carried: &Carry::default(),
            config: &limits(),
        })
    }

    #[test_id(twc533c)]
    #[test]
    fn a_wake_asks_the_source_about_each_green_batch_with_a_head() {
        let listed = json!([
            {"batch_id": "b1", "repo": "r", "version": 4, "head": "abc", "state": "GREEN"},
            {"batch_id": "b2", "repo": "r", "version": 1, "head": "def", "state": "SUBMITTED"},
            {"batch_id": "b3", "repo": "r", "version": 1, "head": "", "state": "GREEN"}
        ])
        .to_string();
        let d = woke_with(Ok(&listed));
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, wire::ANCESTRY_READ);
        let asked: AncestryAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(
            asked.batches,
            [Batch {
                id: "b1".into(),
                repo: "r".into(),
                version: "4".into(),
                head: "abc".into()
            }]
        );
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(tnmji0a)]
    #[test]
    fn a_batch_whose_head_is_on_the_landing_ref_is_landed_under_the_reconcilers_name() {
        let d = turn(&seen(&[("b1", Some(false)), ("b2", Some(true))]));
        assert_eq!(
            lands(&d),
            [[
                "land",
                "b2",
                "--expect",
                "GREEN",
                "--version",
                "4",
                "--actor",
                "reconciler",
                "--sha",
                "b2-head"
            ]]
        );
    }

    #[test_id(tqujp25)]
    #[test]
    fn a_batch_whose_head_is_not_on_the_landing_ref_asks_nothing() {
        let d = turn(&seen(&[("b1", Some(false))]));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!(d.carry.keep, Default::default());
    }

    #[test_id(txpjxxh)]
    #[test]
    fn a_head_git_could_not_compare_is_unreadable_and_lands_nothing() {
        let d = turn(&seen(&[("b1", None)]));
        assert!(lands(&d).is_empty());
        assert!(d.carry.keep.unreadable.is_some());
    }

    #[test_id(truzpgb)]
    #[test]
    fn an_unreadable_batch_list_reaches_the_row_as_unreadable_through_the_source() {
        let d = woke_with(Err("store down"));
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let asked: AncestryAsk = serde_json::from_str(&p.input).unwrap();
        assert!(asked.unread.is_some());
        let mut s = seen(&[]);
        s.unread = asked.unread;
        let d = turn(&s);
        assert!(d.effects.is_empty());
        assert!(d.carry.keep.unreadable.is_some());
    }

    #[test_id(tf8a0fb)]
    #[test]
    fn no_batch_is_landed_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let mut s = seen(&[("b2", Some(true))]);
        s.held = Some("reconciler: skipped — world is halted".into());
        let d = turn(&s);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(teirit7)]
    #[test]
    fn a_source_reported_down_lands_nothing_and_is_handed_on_past_the_grace() {
        let turns = standing(
            &Decide::default(),
            &limits(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(
                wire::ANCESTRY_READ,
                "source-reconciler exited: exit status: 3",
            ),
        );
        assert!(turns.iter().all(|d| lands(d).is_empty()));
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(
            raised,
            [(
                "reconciler:batch-landed".to_string(),
                "reconciler row batch-landed: its reading has gone unanswered past grace"
                    .to_string()
            )]
        );
    }

    #[test_id(t9fb5og)]
    #[test]
    fn landings_that_do_not_close_the_gap_are_handed_on_at_the_handoff_count() {
        let answer = answered(wire::ANCESTRY_READ, &seen(&[("b2", Some(true))]));
        let turns = standing(
            &Decide::default(),
            &limits(),
            BACKSTOP_MS,
            3_600_000,
            &answer,
        );
        let landed: usize = turns.iter().map(|d| lands(d).len()).sum();
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(landed, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:batch-landed".to_string(),
                "reconciler row batch-landed: GREEN batches on their landing ref but not LANDED: b2 in r".to_string()
            )]
        );
    }

    #[test_id(tj0ogic)]
    #[test]
    fn the_config_is_the_limits_every_row_reads() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
    }
}
