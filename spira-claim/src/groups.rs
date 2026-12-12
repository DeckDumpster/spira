//! What `bias show` says of each group: how many items its rule matches, how many are
//! claimable and how long the longest has waited, and where the next claim goes. Pure: it
//! orders with the sort the builder's claim uses.

use std::collections::{BTreeMap, BTreeSet};

use spira_store::bias::{GroupLine, NextClaim, Standing};

use crate::rank::{self, EpicLookup, Grouping, ReadyRow};

/// An item whose lifecycle state is not LANDED, SUPERSEDED, DROPPED or DONE.
pub struct Matchable {
    pub row: ReadyRow,
    /// The claim view rates it claimable.
    pub claimable: bool,
    /// An unheld REWORK item with a tip, which the claim ranks ahead of fresh work.
    pub rework: bool,
    /// When it entered READY or REWORK.
    pub waiting_since: Option<i64>,
}

pub const GROUP_REPAIR: &str = "repair";
pub const REASON_EXPRESS: &str = "express";
pub const REASON_REWORK: &str = "REWORK";
pub const REASON_REPAIR: &str = "repairs rank ahead of every group";
pub const REASON_FIRST: &str = "first in order with claimable work";

pub fn standing(
    rules: &[String],
    parents: &BTreeMap<String, ReadyRow>,
    repair_labels: &[String],
    items: &[Matchable],
    now: i64,
) -> Standing {
    let rows: Vec<ReadyRow> = items.iter().map(|i| i.row.clone()).collect();
    let grouping = Grouping {
        rules,
        parents,
        repair_labels,
    };
    let name = |at: usize| rules.get(at).map_or("rest", String::as_str).to_string();
    let mut groups: Vec<GroupLine> = (0..=rules.len())
        .map(|at| GroupLine {
            group: name(at),
            matched: 0,
            claimable: 0,
            longest_wait_s: None,
        })
        .collect();
    for item in items {
        let place = grouping.place(&item.row, &rows);
        if place.repair {
            continue;
        }
        let line = &mut groups[place.group];
        line.matched += 1;
        if item.claimable {
            line.claimable += 1;
            let waited = item.waiting_since.map(|t| (now - t).max(0));
            line.longest_wait_s = line.longest_wait_s.max(waited);
        }
    }
    let claimable: Vec<ReadyRow> = items
        .iter()
        .filter(|i| i.claimable)
        .map(|i| i.row.clone())
        .collect();
    let rework: BTreeSet<String> = items
        .iter()
        .filter(|i| i.claimable && i.rework)
        .map(|i| i.row.id.clone())
        .collect();
    let next = rank::rank(
        &claimable,
        &EpicLookup::default(),
        &BTreeSet::new(),
        &rework,
        Some(&grouping),
    )
    .into_iter()
    .next()
    .map(|top| NextClaim {
        group: if top.place.repair {
            GROUP_REPAIR.to_string()
        } else {
            name(top.place.group)
        },
        reason: if top.express == 0 {
            REASON_EXPRESS
        } else if top.rework == 0 {
            REASON_REWORK
        } else if top.place.repair {
            REASON_REPAIR
        } else {
            REASON_FIRST
        }
        .to_string(),
    });
    Standing { groups, next }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, label: &str, claimable: bool) -> Matchable {
        Matchable {
            row: ReadyRow {
                id: id.into(),
                priority: Some(2),
                labels: vec![label.into()],
                issue_type: Some("task".into()),
                ..Default::default()
            },
            claimable,
            rework: false,
            waiting_since: claimable.then_some(1_000),
        }
    }

    fn rules() -> Vec<String> {
        ["label:a", "label:b", "label:c"].map(String::from).to_vec()
    }

    #[test_id(tzirwj4)]
    #[test]
    fn a_group_wholly_in_flight_is_matched_but_not_claimable_and_the_next_claim_passes_on() {
        let items = [
            item("a1", "a", false),
            item("b1", "b", true),
            item("b2", "b", true),
            item("c1", "c", true),
            item("x", "other", true),
        ];
        let s = standing(&rules(), &BTreeMap::new(), &[], &items, 1_600);
        let seen: Vec<(&str, usize, usize, Option<i64>)> = s
            .groups
            .iter()
            .map(|g| (g.group.as_str(), g.matched, g.claimable, g.longest_wait_s))
            .collect();
        assert_eq!(
            seen,
            [
                ("label:a", 1, 0, None),
                ("label:b", 2, 2, Some(600)),
                ("label:c", 1, 1, Some(600)),
                ("rest", 1, 1, Some(600)),
            ]
        );
        assert_eq!(
            s.next,
            Some(NextClaim {
                group: "label:b".into(),
                reason: REASON_FIRST.into()
            })
        );
    }

    #[test_id(t3rehal)]
    #[test]
    fn the_next_claim_is_named_by_express_and_by_rework_when_either_leads() {
        let mut items = [item("a1", "a", true), item("x", "other", true)];
        items[1].rework = true;
        let s = standing(&rules(), &BTreeMap::new(), &[], &items, 2_000);
        assert_eq!(
            s.next,
            Some(NextClaim {
                group: "rest".into(),
                reason: REASON_REWORK.into()
            })
        );
        items[0].row.express = true;
        let s = standing(&rules(), &BTreeMap::new(), &[], &items, 2_000);
        assert_eq!(
            s.next.map(|n| (n.group, n.reason)),
            Some(("label:a".into(), REASON_EXPRESS.into()))
        );
    }

    #[test_id(t0o8aap)]
    #[test]
    fn with_nothing_claimable_there_is_no_next_claim() {
        let s = standing(
            &rules(),
            &BTreeMap::new(),
            &[],
            &[item("a1", "a", false)],
            2_000,
        );
        assert_eq!(s.next, None);
        assert_eq!(s.groups[0].matched, 1);
    }
}
