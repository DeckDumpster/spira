//! Grafana loads one notification policy tree, and two provisioning files naming `policies` replace
//! each other, so the tree is assembled: the root policy's own routes follow every rule's routes,
//! each read from `spira/metrics/alert-routes/<uid>.yaml`.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

use serde_yaml::Value;
use std::path::Path;

pub const ROUTES: &str = "spira/metrics/alert-routes";
pub const POLICIES: &str = "policies.yaml";
pub const STALL_KEY: &str = "SPIRA_THROUGHPUT_STALL_SECS";
pub const WATCHDOG_KEY: &str = "SPIRA_WATCHDOG_BOUND_SECS";

pub const CUT_KEY: &str = "SPIRA_TRANSITIONS_CUT_BOUND";
pub const PR_KEY: &str = "SPIRA_TRANSITIONS_PR_BOUND";
pub const ROUNDS_KEY: &str = "SPIRA_ROUND_MAX_OPEN";
pub const GAVE_WAY_KEY: &str = "SPIRA_TRANSITIONS_GAVE_WAY_MAX";

/// The configured numbers a rule file may name by `${KEY}` placeholder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub stall_secs: u64,
    pub watchdog_secs: u64,
    pub cut_secs: u64,
    pub pr_secs: u64,
    pub round_max_open: u64,
    pub gave_way_max: u64,
}

impl Bounds {
    /// Each bound as `number_of` reads its key.
    pub fn read(number_of: impl Fn(&str) -> Result<u64, String>) -> Result<Bounds, String> {
        Ok(Bounds {
            stall_secs: number_of(STALL_KEY)?,
            watchdog_secs: number_of(WATCHDOG_KEY)?,
            cut_secs: number_of(CUT_KEY)?,
            pr_secs: number_of(PR_KEY)?,
            round_max_open: number_of(ROUNDS_KEY)?,
            gave_way_max: number_of(GAVE_WAY_KEY)?,
        })
    }
}

/// `text` with each `${KEY}` placeholder of `bounds` replaced by its number.
pub fn with_bounds(text: &str, bounds: Bounds) -> String {
    [
        (STALL_KEY, bounds.stall_secs),
        (WATCHDOG_KEY, bounds.watchdog_secs),
        (CUT_KEY, bounds.cut_secs),
        (PR_KEY, bounds.pr_secs),
        (ROUNDS_KEY, bounds.round_max_open),
        (GAVE_WAY_KEY, bounds.gave_way_max),
    ]
    .iter()
    .fold(text.to_string(), |text, (key, secs)| {
        text.replace(&format!("${{{key}}}"), &secs.to_string())
    })
}

/// The tree: `policies` (the root policy) with the routes of each `(file name, text)` placed ahead of
/// its own, in file-name order. A file holds a list of routes, each matching the `spira_rule` its
/// file is named for.
pub fn assemble(policies: &str, routes: &[(String, String)]) -> Result<String, String> {
    let mut doc: Value = serde_yaml::from_str(policies).map_err(|e| format!("{POLICIES}: {e}"))?;
    let root = doc
        .get_mut("policies")
        .and_then(|p| p.get_mut(0))
        .and_then(Value::as_mapping_mut)
        .ok_or(format!("{POLICIES}: no root policy"))?;
    let mut sorted: Vec<_> = routes.iter().collect();
    sorted.sort();
    let mut all = Vec::new();
    for (file, text) in sorted {
        let rule = file.strip_suffix(".yaml").unwrap_or(file);
        let list: Vec<Value> = serde_yaml::from_str(text).map_err(|e| format!("{file}: {e}"))?;
        if list.is_empty() {
            return Err(format!("{file}: holds no route"));
        }
        for route in list {
            if !matches_only(&route, rule) {
                return Err(format!(
                    "{file}: a route does not match `spira_rule` = {rule}, the rule the file is named for"
                ));
            }
            all.push(route);
        }
    }
    let own = root
        .remove("routes")
        .and_then(|r| r.as_sequence().cloned())
        .unwrap_or_default();
    all.extend(own);
    root.insert("routes".into(), Value::Sequence(all));
    serde_yaml::to_string(&doc).map_err(|e| e.to_string())
}

/// The provisioning file that deletes what `staged`, the files Grafana was last given, hold and
/// `next` no longer does: Grafana keeps a rule or contact point whose file entry is gone. A deletion
/// already owed is carried, since the start that was to apply it may have failed.
pub fn retirements(staged: &[String], next: &[String]) -> Result<Option<String>, String> {
    let held = uids(staged, true)?;
    let kept = uids(next, false)?;
    let mut doc = serde_yaml::Mapping::new();
    for (key, held, kept) in [
        ("deleteRules", held.0, kept.0),
        ("deleteContactPoints", held.1, kept.1),
    ] {
        let gone: Vec<Value> = held
            .difference(&kept)
            .map(|uid| {
                let entry = [
                    ("orgId", Value::from(1)),
                    ("uid", Value::from(uid.as_str())),
                ];
                Value::Mapping(entry.into_iter().map(|(k, v)| (k.into(), v)).collect())
            })
            .collect();
        if !gone.is_empty() {
            doc.insert(key.into(), gone.into());
        }
    }
    if doc.is_empty() {
        return Ok(None);
    }
    doc.insert("apiVersion".into(), 1.into());
    serde_yaml::to_string(&doc)
        .map(Some)
        .map_err(|e| e.to_string())
}

type Uids = std::collections::BTreeSet<String>;

/// The rule and contact point uids of `files`, with those already owed a deletion when `owed`.
fn uids(files: &[String], owed: bool) -> Result<(Uids, Uids), String> {
    fn items<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
        v.get(key)
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
    }
    let uid = |v: &Value| v.get("uid").and_then(Value::as_str).map(str::to_string);
    let (mut rules, mut contacts) = (Uids::new(), Uids::new());
    for text in files {
        let doc: Value = serde_yaml::from_str(text).map_err(|e| e.to_string())?;
        rules.extend(
            items(&doc, "groups")
                .flat_map(|g| items(g, "rules"))
                .filter_map(uid),
        );
        contacts.extend(
            items(&doc, "contactPoints")
                .flat_map(|c| items(c, "receivers"))
                .filter_map(uid),
        );
        if owed {
            rules.extend(items(&doc, "deleteRules").filter_map(uid));
            contacts.extend(items(&doc, "deleteContactPoints").filter_map(uid));
        }
    }
    Ok((rules, contacts))
}

fn matches_only(route: &Value, rule: &str) -> bool {
    route
        .get("object_matchers")
        .and_then(Value::as_sequence)
        .is_some_and(|ms| {
            ms.iter().any(|m| {
                let m: Vec<&str> = m
                    .as_sequence()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                m == ["spira_rule", "=", rule]
            })
        })
}

/// The assembled policies of a provisioning directory and a routes directory.
pub fn assemble_dirs(provisioning: &Path, routes: &Path) -> Result<String, String> {
    let file = provisioning.join("alerting").join(POLICIES);
    let policies =
        std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(routes) {
        for entry in entries {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().is_some_and(|e| e == "yaml") {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                files.push((name.into_owned(), text));
            }
        }
    }
    assemble(&policies, &files)
}

/// The assembled policies of a tree.
pub fn assemble_tree(tree: &Path) -> Result<String, String> {
    assemble_dirs(
        &tree.join("spira/metrics/grafana/provisioning"),
        &tree.join(ROUTES),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "policies:\n  - receiver: bus\n    routes:\n      - receiver: escalate\n        object_matchers: [[spira_escalate_after, \"=\", 1h]]\n";
    #[test_id(tkkygeb)]
    #[test]
    fn every_placeholder_takes_its_own_seconds_and_other_text_is_left_alone() {
        let text = "[${SPIRA_THROUGHPUT_STALL_SECS}s] from: ${SPIRA_THROUGHPUT_STALL_SECS} [5m] > ${SPIRA_WATCHDOG_BOUND_SECS}";
        let keyed = |key: &str| {
            Ok(match key {
                STALL_KEY => 7200,
                WATCHDOG_KEY => 240,
                CUT_KEY => 11,
                PR_KEY => 12,
                GAVE_WAY_KEY => 14,
                _ => 13,
            })
        };
        let bounds = Bounds::read(keyed).unwrap();
        assert_eq!(with_bounds(text, bounds), "[7200s] from: 7200 [5m] > 240");
        let transitions =
            "${SPIRA_TRANSITIONS_CUT_BOUND} ${SPIRA_TRANSITIONS_PR_BOUND} ${SPIRA_ROUND_MAX_OPEN} ${SPIRA_TRANSITIONS_GAVE_WAY_MAX}";
        assert_eq!(with_bounds(transitions, bounds), "11 12 13 14");
    }

    fn route(rule: &str) -> String {
        format!(
            "- receiver: bus\n  object_matchers: [[spira_rule, \"=\", {rule}]]\n  continue: true\n"
        )
    }
    fn receivers(text: &str) -> Vec<String> {
        let doc: Value = serde_yaml::from_str(text).unwrap();
        doc["policies"][0]["routes"]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|r| {
                r["object_matchers"][0][2]
                    .as_str()
                    .unwrap_or("?")
                    .to_string()
            })
            .collect()
    }

    #[test_id(t7hvt3q)]
    #[test]
    fn each_rules_routes_come_ahead_of_the_shared_ones_whatever_order_they_are_given() {
        let a = ("a.yaml".to_string(), route("a"));
        let b = ("b.yaml".to_string(), route("b"));
        let one = assemble(ROOT, &[a.clone(), b.clone()]).unwrap();
        let other = assemble(ROOT, &[b, a]).unwrap();
        assert_eq!(one, other);
        assert_eq!(receivers(&one), ["a", "b", "1h"]);
    }

    #[test_id(tux3x09)]
    #[test]
    fn a_route_that_matches_another_rule_than_its_file_names_is_refused() {
        let refused = assemble(ROOT, &[("a.yaml".into(), route("b"))]).unwrap_err();
        assert!(refused.contains("a.yaml"), "{refused}");
    }

    #[test_id(tg8jbli)]
    #[test]
    fn a_file_with_no_route_is_refused() {
        assert!(assemble(ROOT, &[("a.yaml".into(), "[]".into())]).is_err());
    }
}
