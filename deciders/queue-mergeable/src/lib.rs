//! QUEUE MERGEABLE: every CERTIFIED branch still merges onto its repository's landing ref. The
//! CERTIFIED beads arrive as a store read; `source-reconciler` tries each `spira/<id>` branch of a
//! queued repository against its base; one that conflicts is ejected for a rebase, one a turn.

use std::collections::BTreeSet;

use decider::{Arg, Ask, Decider, Decision, Input, Row, Values};
use serde_json::Value;

use crate::host_wire::{self as host, Carry, HostRow, Judged};
use crate::reconciler_wire::{self as wire, EjectStep, MergesAsk, MergesSeen};
use crate::row_hysteresis::{self as hysteresis, Limits};

pub const NAME: &str = "queue-mergeable";
const CERTIFIED: &str = "certified";
const ROW: HostRow = HostRow {
    row: hysteresis::Row {
        name: NAME,
        resource: "certified-branches",
        verb: "eject-branch",
        frees: false,
    },
    read: wire::MERGES_READ,
    steps: true,
};

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![Ask::read(
                CERTIFIED,
                ["list", "--state", "CERTIFIED"].map(Arg::text).to_vec(),
            )],
        }
    }
}

/// The CERTIFIED beads; a list that cannot be read names none, as the reconciler read it.
fn certified(input: &Input<'_, Carry, Limits>) -> BTreeSet<String> {
    let rows: Vec<Value> = input
        .facts
        .ok()
        .and_then(|f| f.read(CERTIFIED).ok())
        .and_then(|p| serde_json::from_str(p).ok())
        .unwrap_or_default();
    rows.iter()
        .filter_map(|r| r["bead_id"].as_str().map(str::to_string))
        .collect()
}

fn judge(body: &str, now: u64) -> Result<Judged, String> {
    let seen: MergesSeen = serde_json::from_str(body)
        .map_err(|e| format!("{}: unreadable: {e}", wire::MERGES_READ))?;
    if seen.held.is_some() {
        return Ok(Judged::held());
    }
    let (mut gap, mut unreadable, mut first, mut stuck) = (0.0, None, None, vec![]);
    for b in &seen.branches {
        match b.mergeable {
            Some(false) => {
                gap += 1.0;
                stuck.push(format!("spira/{} in {}", b.id, b.repo));
                first.get_or_insert(b);
            }
            Some(true) => {}
            None => {
                unreadable.get_or_insert(format!("cannot read spira/{} in {}", b.id, b.repo));
            }
        }
    }
    let eject = first.map(|b| {
        host::step(
            wire::QUEUE_EJECT,
            NAME,
            now,
            0,
            &EjectStep {
                repo: b.repo.clone(),
                id: b.id.clone(),
            },
        )
    });
    let what = if stuck.is_empty() {
        String::new()
    } else {
        format!(
            "certified branches no longer merge: {}",
            hysteresis::named(&stuck)
        )
    };
    Ok(Judged::of(gap, unreadable, eject.into_iter().collect()).saying(what))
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
        let ask = MergesAsk {
            certified: certified(input),
        };
        host::turn(&ROW, input, input.config, &ask, |body| {
            judge(body, input.now_ms)
        })
    }
}

#[cfg(test)]
mod tests {
    use decider::{Effect, Event, Facts};
    use serde_json::json;

    use super::*;
    use crate::host_wire::fixture::*;
    use crate::reconciler_wire::BranchSeen;
    use crate::row_hysteresis::fixture::{limits, values, BACKSTOP_MS, GRACE_MS, HANDOFF};

    fn seen(branches: &[(&str, Option<bool>)]) -> MergesSeen {
        MergesSeen {
            branches: branches
                .iter()
                .map(|(id, m)| BranchSeen {
                    repo: "r".into(),
                    id: id.to_string(),
                    base: "local/main".into(),
                    mergeable: *m,
                })
                .collect(),
            ..MergesSeen::default()
        }
    }

    fn turn(s: &MergesSeen) -> Decision<Carry> {
        looked(
            &Decide::default(),
            &limits(),
            1_000,
            &Carry::default(),
            &answered(wire::MERGES_READ, s),
        )
    }

    #[test_id(ttlv1b6)]
    #[test]
    fn a_wake_asks_the_source_about_each_certified_bead() {
        let facts = Facts {
            reads: [(
                CERTIFIED.to_string(),
                json!([{"bead_id": "sp-a", "state": "CERTIFIED"}]).to_string(),
            )]
            .into(),
            ..Facts::default()
        };
        let d = Decide::default().decide(&Input {
            event: &Event::Woke,
            now_ms: 0,
            facts: Ok(&facts),
            delivered: &[],
            carried: &Carry::default(),
            config: &limits(),
        });
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let asked: MergesAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(asked.certified, ["sp-a".to_string()].into());
    }

    #[test_id(troiqlc)]
    #[test]
    fn a_certified_branch_that_no_longer_merges_is_ejected() {
        let d = turn(&seen(&[("sp-a", Some(true)), ("sp-b", Some(false))]));
        assert_eq!(
            steps(&d.effects),
            [(
                wire::QUEUE_EJECT.to_string(),
                json!({"repo": "r", "id": "sp-b"})
            )]
        );
    }

    #[test_id(tuepald)]
    #[test]
    fn nothing_is_ejected_while_every_branch_merges() {
        let d = turn(&seen(&[("sp-a", Some(true))]));
        assert!(d.effects.is_empty(), "{:?}", d.effects);
    }

    #[test_id(tg2rtmb)]
    #[test]
    fn a_branch_git_could_not_try_is_unreadable_and_ejects_nothing() {
        let d = turn(&seen(&[("sp-a", None)]));
        assert!(steps(&d.effects).is_empty());
        assert!(d.carry.keep.unreadable.is_some());
    }

    #[test_id(txqtjmy)]
    #[test]
    fn nothing_is_ejected_while_the_world_is_halted_or_the_remedies_lane_is_stopped() {
        let mut s = seen(&[("sp-b", Some(false))]);
        s.held = Some("reconciler: skipped — remedies lane stopped".into());
        assert!(turn(&s).effects.is_empty());
    }

    #[test_id(tnnoonc)]
    #[test]
    fn a_source_reported_down_ejects_nothing_and_is_handed_on_past_the_grace() {
        let turns = standing(
            &Decide::default(),
            &limits(),
            BACKSTOP_MS,
            GRACE_MS,
            &failed(wire::MERGES_READ, "source-reconciler exited"),
        );
        assert!(turns.iter().all(|d| steps(&d.effects).is_empty()));
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(raised.len(), 1);
        assert_eq!(raised[0].0, "reconciler:queue-mergeable");
    }

    #[test_id(t4bx5ao)]
    #[test]
    fn ejections_that_do_not_close_the_gap_are_handed_on_at_the_handoff_count() {
        let answer = answered(wire::MERGES_READ, &seen(&[("sp-b", Some(false))]));
        let turns = standing(
            &Decide::default(),
            &limits(),
            BACKSTOP_MS,
            3_600_000,
            &answer,
        );
        let ejected = turns.iter().flat_map(|d| steps(&d.effects)).count();
        let raised: Vec<_> = turns.iter().flat_map(|d| incidents(&d.effects)).collect();
        assert_eq!(ejected, HANDOFF as usize);
        assert_eq!(
            raised,
            [(
                "reconciler:queue-mergeable".to_string(),
                "reconciler row queue-mergeable: certified branches no longer merge: spira/sp-b in r".to_string()
            )]
        );
    }

    #[test_id(tv81ruv)]
    #[test]
    fn the_config_is_the_limits_every_row_reads() {
        assert_eq!(Decide::configure(&values(&[])), Ok(limits()));
    }
}
