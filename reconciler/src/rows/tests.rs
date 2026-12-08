use std::time::Duration;

use spira_store::lc_call::LcClient;
use store_view::Projection;

use super::*;
use crate::{Config, Seams};

fn lookup_but(
    missing: &'static str,
    value_of: &'static dyn Fn(&str) -> String,
) -> impl Fn(&str) -> Result<String, String> {
    move |k: &str| {
        if k == missing {
            Err(format!("{k} is not declared"))
        } else {
            Ok(value_of(k))
        }
    }
}

fn config_with(get: &dyn Fn(&str) -> Result<String, String>) -> Result<Config, String> {
    Config::from_lookup(
        get,
        Seams::bare(),
        "run".into(),
        "home".into(),
        0,
        "2026-12-06T00:00:00Z".into(),
    )
}

fn value_of(key: &str) -> String {
    if key == "SPIRA_METRICS_ENDPOINT" {
        String::new()
    } else {
        "5".into()
    }
}

#[test_id(towmsu7)]
#[test]
fn every_invariant_declares_a_desired_side_that_names_a_store_prefix_a_view_or_a_config_key() {
    let mut declared: Vec<&str> = DECLARED.iter().map(|d| d.row).collect();
    let mut owned: Vec<&str> = DUTY_ROWS.to_vec();
    declared.sort_unstable();
    owned.sort_unstable();
    assert_eq!(declared, owned);
    for d in &DECLARED {
        assert!(
            !d.desired.is_empty(),
            "{} names no source for its desired side",
            d.row
        );
        for source in d.desired {
            let named = match source {
                Desired::Prefixes(p) => !p.is_empty() && p.iter().all(|p| p.ends_with('/')),
                Desired::View(v) => !v.is_empty(),
                Desired::Config(k) => !k.is_empty() && k.iter().all(|k| !k.is_empty()),
            };
            assert!(named, "{}: {source:?} names nothing", d.row);
        }
    }
}

#[test_id(t5xeib9)]
#[test]
fn a_row_wakes_only_on_the_prefixes_its_desired_side_declares() {
    let epic = reads_of("epic-edges");
    let fleet = reads_of("fleet");
    assert_eq!(epic.prefixes, ["planning/"]);
    assert!(fleet.prefixes.iter().all(|p| !epic.prefixes.contains(p)));
    assert!(
        reads_of("disk").is_empty(),
        "a row whose desired side is config alone waits for the backstop"
    );
}

#[test_id(tgljf47)]
#[test]
fn every_declared_prefix_is_one_the_stores_watch_names() {
    let p = Projection::new(
        LcClient::socket("nowhere"),
        Duration::from_secs(1),
        std::sync::Arc::new(std::time::Instant::now),
    );
    let watched = p.watch_prefixes();
    for d in &DECLARED {
        for source in d.desired {
            if let Desired::Prefixes(prefixes) = source {
                for prefix in *prefixes {
                    assert!(
                        watched.contains(prefix),
                        "{} reads {prefix}, which the watch does not name",
                        d.row
                    );
                }
            }
        }
    }
}

#[test_id(tyvki1m)]
#[test]
fn every_config_key_a_row_reads_is_read_by_the_reconciler_and_registered() {
    let conf_d = spira_config::resolve::locate_home_for_process()
        .unwrap()
        .join("conf.d");
    for key in config_keys() {
        assert!(
            Config::KEYS.contains(&key),
            "{key} is not read by Config::from_lookup"
        );
        assert!(
            conf_d.join(key).is_file(),
            "{key} is not registered under spira/conf.d"
        );
    }
}

#[test_id(tdread5)]
#[test]
fn the_reconciler_refuses_to_start_without_a_key_a_row_reads_and_names_it() {
    assert!(
        config_with(&lookup_but("", &value_of)).is_ok(),
        "the fixture must start before a key is removed"
    );
    for key in config_keys() {
        let refused = config_with(&lookup_but(key, &value_of))
            .err()
            .unwrap_or_else(|| panic!("started without {key}"));
        assert!(refused.contains(key), "{key}: {refused}");
    }
}

#[test_id(t8yh9oq)]
#[test]
fn a_ceiling_that_is_not_a_number_refuses_naming_its_key_and_an_empty_one_declares_none() {
    let with = |value: &'static str| {
        config_with(&move |k: &str| {
            Ok(if k == "SPIRA_MAX_LIVE_DWARVES" {
                value.to_string()
            } else {
                value_of(k)
            })
        })
    };
    assert!(with("many")
        .err()
        .unwrap()
        .contains("SPIRA_MAX_LIVE_DWARVES"));
    assert_eq!(with("").unwrap().max_live_dwarves, None);
    assert_eq!(with("7").unwrap().max_live_dwarves, Some(7));
}
