//! `goodput_keys` — the goodput rate and each section's observed time and freshness, from one live
//! `spira-lc section snapshot`. A reading the snapshot does not carry is an absent key, never 0.
//! `-` is a declared none (no floor, no distance function), distinct from an absent key's `?`.

use super::{inputs, push, Kv};
use crate::quoting::parse_iso8601;
use serde_json::Value;
use spira_desired_state::section::parse_duration;
use spira_store::lc_call::LcClient;

pub fn goodput_keys() -> Kv {
    let Some(client) = crate::store::client() else {
        return Kv::new();
    };
    keys_at(&store_view::through_views(client))
}

/// The live snapshot's goodput keys: the rate, observed times and freshness are read off its sections.
pub fn keys_at(client: &LcClient) -> Kv {
    let Some(snap) = crate::store::answer_on(client, &["section", "snapshot"])
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    else {
        return Kv::new();
    };
    let mut out = Kv::new();
    let entries: Vec<&Value> = snap["sections"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let sections: Vec<&Value> = entries.iter().filter_map(|e| e.get("section")).collect();
    let by_ref = |r: &str| sections.iter().find(|s| section_ref(s) == r).copied();

    let lifecycle = by_ref("Lifecycle/all");
    if let Some(n) = lifecycle.and_then(|s| number(&s["status"]["goodput_rate_24h"]["value"])) {
        push(&mut out, "SP_GP_RATE", n);
    }
    if let Some(s) = lifecycle {
        push(
            &mut out,
            "SP_GP_TARGET",
            number(&s["spec"]["goodput_rate_floor"]["value"]).unwrap_or_else(|| "-".to_string()),
        );
    }

    push(&mut out, "SP_GP_SEC_N", sections.len().to_string());
    let mut turns: Option<i64> = None;
    for (i, entry) in entries.iter().enumerate() {
        let Some(s) = entry.get("section") else {
            continue;
        };
        let r = section_ref(s);
        let fresh = entry["freshness"]["state"].as_str().map(str::to_lowercase);
        push(&mut out, &format!("SP_GP_SEC{i}_REF"), plain(&r));
        let observed = s["metadata"]["observedAt"].as_str().and_then(parse_iso8601);
        if let Some(t) = observed {
            push(&mut out, &format!("SP_GP_SEC{i}_AT"), t.to_string());
        }
        if let Some(f) = fresh {
            // Fresh while its age is at most `max_age`, so stale from the second after.
            let age = s["metadata"]["max_age"].as_str().and_then(parse_duration);
            if let Some((t, max)) = observed.zip(age).filter(|_| f == "fresh") {
                turns = turns.into_iter().chain([t + max as i64 + 1]).min();
            }
            push(&mut out, &format!("SP_GP_SEC{i}_FRESH"), f);
        }
    }
    if let Some(at) = turns {
        push(&mut out, inputs::DUE, at.to_string());
    }
    out
}

/// The supervisor's merge quotes every value, so only a line break could escape it; `@` in a step's
/// `member@tip` target must survive, which the allowlist in `quoting::sanitize` would not allow.
fn plain(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn section_ref(s: &Value) -> String {
    format!(
        "{}/{}",
        s["kind"].as_str().unwrap_or("?"),
        s["metadata"]["name"].as_str().unwrap_or("?")
    )
}

/// A JSON number as text, whole values without a fraction; `None` for anything that is not one.
fn number(v: &Value) -> Option<String> {
    let f = v.as_f64()?;
    Some(if f.fract() == 0.0 {
        format!("{f:.0}")
    } else {
        format!("{f:.1}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::scripted::client;
    use serde_json::json;

    fn section(
        kind: &str,
        name: &str,
        status: serde_json::Value,
        observed: Option<&str>,
        actions: serde_json::Value,
        distance: bool,
    ) -> serde_json::Value {
        let mut s = json!({ "apiVersion": "spira/v1", "kind": kind, "metadata": { "name": name, "owner": "o", "target_latency": "5m", "max_age": "15m" }, "status": status, "actions": actions });
        if let Some(at) = observed {
            s["metadata"]["observedAt"] = json!(at);
        }
        if distance {
            s["distance"] = json!({ "fn": "x", "open": 1.0, "close": 0.0 });
        }
        let state = if observed.is_some() { "Fresh" } else { "Stale" };
        json!({ "key": format!("telemetry/sections/{kind}/{name}"), "section": s, "freshness": { "state": state } })
    }

    fn snapshot() -> String {
        json!({
            "list_rev": 9,
            "sections": [
                section("DwarfFleet", "pokebot", json!({ "repeat_identity_open": { "value": 1.0, "window": "1h" } }), Some("2026-11-12T14:09:48Z"), json!([]), true),
                section("Lifecycle", "all", json!({ "landed_24h": { "value": 80.0, "window": "24h" }, "goodput_rate_24h": { "value": 74.0, "window": "24h" } }), Some("2026-11-12T14:09:20Z"), json!([]), false),
                section("Alarms", "all", json!({}), None, json!([]), true),
            ],
        })
        .to_string()
    }

    fn stamp(at: &str) -> String {
        parse_iso8601(at).unwrap().to_string()
    }

    fn keys(answer: &str) -> std::collections::HashMap<String, String> {
        let (c, _) = client(&[("section snapshot", 0, answer)]);
        keys_at(&c).into_iter().collect()
    }

    #[test_id(t2v62n1)]
    #[test]
    fn the_live_snapshot_becomes_the_goodput_rate_and_each_sections_observed_time_and_freshness() {
        let k = keys(&snapshot());
        assert_eq!(k["SP_GP_RATE"], "74");
        assert_eq!(k["SP_GP_SEC_N"], "3");
        let row =
            |i: usize| ["REF", "AT", "FRESH"].map(|f| k.get(&format!("SP_GP_SEC{i}_{f}")).cloned());
        assert_eq!(
            row(0),
            [
                Some("DwarfFleet/pokebot".into()),
                Some(stamp("2026-11-12T14:09:48Z")),
                Some("fresh".into())
            ]
        );
        assert_eq!(
            row(2),
            [Some("Alarms/all".into()), None, Some("stale".into())],
            "an unpublished section has no age"
        );
        assert!(
            !k.keys().any(|key| key.ends_with("_DIST")
                || key.contains("BINDING")
                || key.contains("STEP")),
            "no loop's ranking is shown: {k:?}"
        );
    }

    #[test_id(tnato9f)]
    #[test]
    fn the_first_fresh_section_to_turn_stale_names_the_second_it_does() {
        let (c, _) = client(&[("section snapshot", 0, &snapshot())]);
        let kv = keys_at(&c);
        let turns = parse_iso8601("2026-11-12T14:09:20Z").unwrap() + 15 * 60 + 1;
        let due: Vec<_> = kv.iter().filter(|(k, _)| k == inputs::DUE).collect();
        assert_eq!(
            due,
            [&(inputs::DUE.to_string(), turns.to_string())],
            "one time: a fragment keeps one value a key"
        );
    }

    #[test_id(tdg6f6u)]
    #[test]
    fn the_floor_is_the_goodput_target() {
        let with_floor = snapshot().replace(
            r#""status":{"landed_24h""#,
            r#""spec":{"goodput_rate_floor":{"value":5.0,"statute":"s"}},"status":{"landed_24h""#,
        );
        assert_eq!(keys(&with_floor)["SP_GP_TARGET"], "5");
        assert_eq!(keys(&snapshot())["SP_GP_TARGET"], "-");
        let mut no_lifecycle: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        no_lifecycle["sections"].as_array_mut().unwrap().remove(1);
        assert!(!keys(&no_lifecycle.to_string()).contains_key("SP_GP_TARGET"));
    }

    #[test_id(ty4fl3i)]
    #[test]
    fn a_snapshot_that_cannot_be_read_writes_nothing() {
        let (c, _) = client(&[("section snapshot", 1, "")]);
        assert!(keys_at(&c).is_empty());
        assert!(keys("not json").is_empty());
    }

    #[test_id(tctgefv)]
    #[test]
    fn an_unparseable_observed_time_has_no_age() {
        let mut snap: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        snap["sections"][0]["section"]["metadata"]["observedAt"] = json!("yesterday");
        let k = keys(&snap.to_string());
        assert!(
            !k.contains_key("SP_GP_SEC0_AT"),
            "an unparseable time is no time: {k:?}"
        );
    }

    #[test_id(tmzcxd6)]
    #[test]
    fn a_line_break_in_a_value_cannot_start_a_second_key() {
        assert_eq!(plain("a\nSP_X=1"), "a SP_X=1");
        assert_eq!(number(&json!("x")), None);
        assert_eq!(number(&json!(0.25)).as_deref(), Some("0.2"));
    }
}
