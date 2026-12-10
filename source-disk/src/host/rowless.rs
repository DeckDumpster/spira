//! `rowless.read`, for `rowless-beads-check`: the open beads, among those the plan names, that
//! have no lifecycle row.

use deciders::rowless_beads_check::{Limits, Plan, Seen};
use spira_store::lc_call::LcClient;

use crate::sentinel::Env;

pub const FACT: &str = "rowless.read";

/// The store calls a sweep makes.
pub trait Store {
    /// `content list <args>`'s rows.
    fn content_list(&self, args: &[&str]) -> Result<String, String>;
    fn answer(&self, argv: &[&str]) -> Result<String, String>;
}

impl Store for Result<LcClient, String> {
    fn content_list(&self, args: &[&str]) -> Result<String, String> {
        watchtower::lc::content_list_read(self.as_ref().map_err(String::clone)?, args)
    }

    fn answer(&self, argv: &[&str]) -> Result<String, String> {
        self.as_ref()
            .map_err(String::clone)?
            .answer(argv)
            .map_err(|e| e.to_string())
    }
}

fn ids_of(stdout: &str, key: &str) -> Result<Vec<String>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(stdout).map_err(|e| format!("unparsed rows: {e}"))?;
    Ok(rows
        .iter()
        .filter_map(|r| r.get(key).and_then(|v| v.as_str()).map(String::from))
        .collect())
}

/// `open` less those `rows` names, sorted and deduplicated.
pub fn rowless(open: &[String], rows: &[String]) -> Vec<String> {
    let have: std::collections::BTreeSet<&str> = rows.iter().map(String::as_str).collect();
    let mut missing: Vec<String> = open
        .iter()
        .filter(|id| !have.contains(id.as_str()))
        .cloned()
        .collect();
    missing.sort();
    missing.dedup();
    missing
}

/// The bead ids among `ids` that have a lifecycle row.
fn lifecycle_ids(store: &dyn Store, ids: &[String]) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    for chunk in ids.chunks(100) {
        found.extend(ids_of(
            &store.answer(&["list", "--ids", &chunk.join(",")])?,
            "bead_id",
        )?);
    }
    Ok(found)
}

/// NAMED EXCEPTION to lifecycle-guard's bd-status read: a bead with no lifecycle row has no state
/// but the content store's, so this lists the beads it holds live to audit the machine's coverage.
fn open_ids(store: &dyn Store, created_after: Option<i64>) -> Result<Vec<String>, String> {
    let no_row = spira_config::nonwork::no_row_types_arg();
    let bound = created_after.map(|t| watchtower::log::fmt_iso(watchtower::lc::held_bound(t)));
    let mut args = vec![
        "--status",
        "open,in_progress,blocked,deferred",
        "--exclude-type",
        &no_row,
        "--json",
        "--limit",
        "0",
        "--brief",
    ];
    if let Some(bound) = &bound {
        args.extend(["--created-after", bound.as_str()]);
    }
    ids_of(&store.content_list(&args)?, "id")
}

fn planning_watermark(store: &dyn Store) -> Option<u64> {
    serde_json::from_str::<serde_json::Value>(&store.answer(&["plan", "watermark"]).ok()?).ok()?
        ["watermark"]
        .as_u64()
}

/// The watermark, whether it stood still since the plan's, and the candidates with no row. The
/// watermark is read before the rows it stamps; no bead is created without moving it, so between
/// full sweeps an unmoved one leaves only the carried beads to look at.
pub fn sweep(plan: &Plan, store: &dyn Store) -> (Option<u64>, bool, Result<Vec<String>, String>) {
    let watermark = planning_watermark(store);
    let unmoved =
        plan.created_after.is_some() && watermark.is_some() && plan.watermark == watermark;
    let open = if unmoved {
        Ok(vec![])
    } else {
        open_ids(store, plan.created_after)
    };
    let missing = open.and_then(|mut candidates| {
        candidates.extend(plan.carried.iter().cloned());
        candidates.sort();
        candidates.dedup();
        if candidates.is_empty() {
            return Ok(vec![]);
        }
        Ok(rowless(&candidates, &lifecycle_ids(store, &candidates)?))
    });
    (watermark, unmoved, missing)
}

pub fn read(env: &Env, input: &str) -> Result<String, String> {
    let plan: Plan = serde_json::from_str(input).map_err(|e| format!("{FACT}: {e}"))?;
    let number = |key: &str, default: i64| {
        (env.getenv)(key)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(default)
    };
    let (watermark, unmoved, missing) = sweep(&plan, &LcClient::configured());
    super::said(
        FACT,
        &Seen {
            asked: plan,
            watermark,
            unmoved,
            missing,
            limits: Limits {
                cap: number("SPIRA_ROWLESS_CAP", 20).max(1) as usize,
                sustain_secs: number("SPIRA_ROWLESS_SUSTAIN_SECS", 300),
                full_secs: number("SPIRA_ROWLESS_FULL_SWEEP_SECS", 3600).max(1),
            },
        },
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A store holding `open` live beads, rows for `rows`, and planning watermark `watermark`.
    struct Held {
        open: Vec<&'static str>,
        rows: Vec<String>,
        watermark: u64,
        asked: RefCell<Vec<String>>,
    }

    impl Store for Held {
        fn content_list(&self, args: &[&str]) -> Result<String, String> {
            self.asked
                .borrow_mut()
                .push(format!("content list {}", args.join(" ")));
            let rows: Vec<_> = self
                .open
                .iter()
                .map(|id| serde_json::json!({ "id": id }))
                .collect();
            Ok(serde_json::to_string(&rows).unwrap())
        }

        fn answer(&self, argv: &[&str]) -> Result<String, String> {
            self.asked.borrow_mut().push(argv.join(" "));
            match argv {
                ["plan", "watermark"] => Ok(format!("{{\"watermark\":{}}}", self.watermark)),
                ["list", "--ids", ids] => {
                    let rows: Vec<_> = ids
                        .split(',')
                        .filter(|id| self.rows.iter().any(|r| r == id))
                        .map(|id| serde_json::json!({ "bead_id": id }))
                        .collect();
                    Ok(serde_json::to_string(&rows).unwrap())
                }
                other => Err(format!("unexpected {other:?}")),
            }
        }
    }

    fn held(open: Vec<&'static str>, rows: &[&str]) -> Held {
        Held {
            open,
            rows: rows.iter().map(|s| s.to_string()).collect(),
            watermark: 7,
            asked: RefCell::new(vec![]),
        }
    }

    fn plan(created_after: Option<i64>, carried: &[&str], watermark: Option<u64>) -> Plan {
        Plan {
            at: 10_000,
            created_after,
            carried: carried.iter().map(|s| s.to_string()).collect(),
            watermark,
        }
    }

    #[test_id(t0fxu1c)]
    #[test]
    fn a_sweep_finds_the_open_and_carried_beads_with_no_row_and_names_its_bound() {
        let store = held(vec!["sp-b", "sp-a", "sp-c"], &["sp-a"]);
        let (watermark, unmoved, missing) = sweep(&plan(Some(7_300), &["sp-z"], Some(6)), &store);
        assert_eq!((watermark, unmoved), (Some(7), false));
        assert_eq!(missing.unwrap(), ["sp-b", "sp-c", "sp-z"]);
        let asked = store.asked.borrow();
        assert!(
            asked[1].contains("--created-after 1970-01-01T02:00:00"),
            "{asked:?}"
        );
        assert_eq!(asked[2], "list --ids sp-a,sp-b,sp-c,sp-z");
    }

    #[test_id(tc5ro9p)]
    #[test]
    fn an_unmoved_watermark_lists_no_bead_and_looks_only_at_the_carried_ones() {
        let store = held(vec!["sp-b"], &[]);
        let (_, unmoved, missing) = sweep(&plan(Some(7_300), &["sp-z"], Some(7)), &store);
        assert!(unmoved);
        assert_eq!(missing.unwrap(), ["sp-z"]);
        assert!(!store
            .asked
            .borrow()
            .iter()
            .any(|a| a.starts_with("content")));
        let full = held(vec!["sp-b"], &[]);
        let (_, unmoved, missing) = sweep(&plan(None, &[], Some(7)), &full);
        assert!(!unmoved);
        assert_eq!(missing.unwrap(), ["sp-b"]);
    }

    #[test_id(t6kz8xh)]
    #[test]
    fn the_row_lookup_is_asked_in_chunks_of_a_hundred() {
        let ids: Vec<String> = (0..150).map(|i| format!("sp-{i:03}")).collect();
        let store = held(vec![], &[]);
        let carried: Vec<&str> = ids.iter().map(String::as_str).collect();
        let (_, _, missing) = sweep(&plan(None, &carried, None), &store);
        assert_eq!(missing.unwrap().len(), 150);
        let lists = store
            .asked
            .borrow()
            .iter()
            .filter(|a| a.starts_with("list --ids"))
            .count();
        assert_eq!(lists, 2);
    }
}
