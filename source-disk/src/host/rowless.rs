//! `rowless.read`, for `rowless-beads-check`: the open beads, among those the plan names, that
//! have no lifecycle row.

use deciders::rowless_beads_check::{Limits, Plan, Seen};
use spira_otel::metrics::Point;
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

pub const OPEN_SERIES: &str = "spira_rowless_open_items";

pub fn read(env: &Env, input: &str) -> Result<String, String> {
    read_with(env, input, &LcClient::configured())
}

fn read_with(env: &Env, input: &str, store: &dyn Store) -> Result<String, String> {
    let plan: Plan = serde_json::from_str(input).map_err(|e| format!("{FACT}: {e}"))?;
    let number = |key: &str, default: i64| {
        (env.getenv)(key)
            .and_then(|v| v.trim().parse::<i64>().ok())
            .unwrap_or(default)
    };
    let (watermark, unmoved, missing) = sweep(&plan, store);
    if let Ok(ids) = &missing {
        spira_otel::metrics::sink_for(
            (env.cfg)("SPIRA_METRICS_ENDPOINT").ok().as_deref(),
            crate::NAME,
        )
        .push(
            &[Point::Gauge {
                name: OPEN_SERIES,
                value: ids.len() as f64,
            }],
            &[],
        );
    }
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

    /// The series a whole read pushes to the endpoint its configuration names.
    fn pushed(store: &dyn Store) -> Vec<spira_otel::metrics::fixture::Sample> {
        let capture = spira_otel::metrics::fixture::Capture::start();
        let cfg = |key: &str| {
            Ok(match key {
                "SPIRA_METRICS_ENDPOINT" => capture.addr.clone(),
                _ => String::new(),
            })
        };
        let env = Env {
            cfg: &cfg,
            getenv: &|_| None,
            repos: &crate::Real,
            git: &crate::Real,
        };
        let input = serde_json::to_string(&plan(None, &[], None)).unwrap();
        read_with(&env, &input, store).unwrap();
        // Each push is answered once recorded, so the control's arrival ends the read's too.
        spira_otel::metrics::MetricsSink::new(
            Some(&capture.addr),
            "t",
            std::time::Duration::from_secs(5),
        )
        .push(
            &[Point::Gauge {
                name: "control",
                value: 1.0,
            }],
            &[],
        );
        let samples = capture.samples(1);
        assert!(samples.iter().any(|s| s.name == "control"), "{samples:?}");
        samples
            .into_iter()
            .filter(|s| s.name == OPEN_SERIES)
            .collect()
    }

    struct Unreadable(Held);

    impl Store for Unreadable {
        fn content_list(&self, args: &[&str]) -> Result<String, String> {
            self.0.content_list(args)
        }

        fn answer(&self, argv: &[&str]) -> Result<String, String> {
            match argv {
                ["list", ..] => Err("store down".into()),
                _ => self.0.answer(argv),
            }
        }
    }

    #[test_id(t6ryse4)]
    #[test]
    fn a_completed_read_pushes_the_count_of_open_items_with_no_row() {
        let got = pushed(&held(vec!["sp-a", "sp-b", "sp-c"], &["sp-a", "sp-c"]));
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].value, 1.0);
        assert!(got[0].labels.keys().all(|k| k == "service.name"), "{got:?}");
    }

    #[test_id(tla7pu9)]
    #[test]
    fn a_read_whose_rows_could_not_be_read_pushes_no_count() {
        let got = pushed(&Unreadable(held(vec!["sp-a"], &[])));
        assert!(got.is_empty(), "{got:?}");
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
