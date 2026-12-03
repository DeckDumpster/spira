//! `goodput_keys` — the goodput head and each section's distance, age and freshness, from one live
//! `spira-lc section snapshot`. A reading the snapshot does not carry is an absent key, never 0.
//! `-` is a declared none (no floor, no distance function), distinct from an absent key's `?`.

use super::{push, Kv};
use crate::quoting::parse_iso8601;
use ports::Clock;
use reconciler_engine::goodput_pass::legs;
use serde_json::Value;
use spira_store::lc_call::LcClient;

pub fn goodput_keys() -> Kv {
    let Some(client) = crate::store::client() else { return Kv::new() };
    keys_at(&store_view::through_views(client), ports::WallClock.now_ms())
}

/// The live snapshot's goodput keys at `now_ms`: the binding and distances are the engine's own
/// assemble and rank over it, the rate, ages and freshness are read off its sections.
pub fn keys_at(client: &LcClient, now_ms: u64) -> Kv {
    let Some(snap) = crate::store::answer_on(client, &["section", "snapshot"]).and_then(|raw| serde_json::from_str::<Value>(&raw).ok()) else { return Kv::new() };
    let mut out = Kv::new();
    let entries: Vec<&Value> = snap["sections"].as_array().map(|a| a.iter().collect()).unwrap_or_default();
    let sections: Vec<&Value> = entries.iter().filter_map(|e| e.get("section")).collect();
    let by_ref = |r: &str| sections.iter().find(|s| section_ref(s) == r).copied();

    let lifecycle = by_ref("Lifecycle/all");
    if let Some(n) = lifecycle.and_then(|s| number(&s["status"]["landed_24h"]["value"])) {
        push(&mut out, "SP_LC_LANDED_24H", n);
    }
    if let Some(n) = lifecycle.and_then(|s| number(&s["status"]["goodput_rate_24h"]["value"])) {
        push(&mut out, "SP_GP_RATE", n);
    }
    if let Some(s) = lifecycle {
        push(&mut out, "SP_GP_TARGET", number(&s["spec"]["goodput_rate_floor"]["value"]).unwrap_or_else(|| "-".to_string()));
    }

    let view = legs::view(&snap, now_ms).ok();
    if let Some(v) = &view {
        binding_keys(&mut out, &snap, v.binding.as_deref(), &by_ref);
    }

    push(&mut out, "SP_GP_SEC_N", sections.len().to_string());
    for (i, entry) in entries.iter().enumerate() {
        let Some(s) = entry.get("section") else { continue };
        let r = section_ref(s);
        let fresh = entry["freshness"]["state"].as_str().map(str::to_lowercase);
        let gap = view.as_ref().and_then(|v| v.gaps.iter().find(|g| g.open && g.section == r)).and_then(|g| number(&serde_json::json!(g.distance)));
        let fresh_with_view = view.is_some() && fresh.as_deref() == Some("fresh");
        let fresh_and_closed = fresh_with_view && s.get("distance").is_some_and(|d| !d.is_null());
        let no_distance = fresh_with_view && !fresh_and_closed;
        push(&mut out, &format!("SP_GP_SEC{i}_REF"), plain(&r));
        if let Some(d) = gap.or_else(|| fresh_and_closed.then(|| "0".to_string())).or_else(|| no_distance.then(|| "-".to_string())) {
            push(&mut out, &format!("SP_GP_SEC{i}_DIST"), d);
        }
        if let Some(t) = s["metadata"]["observedAt"].as_str().and_then(parse_iso8601) {
            push(&mut out, &format!("SP_GP_SEC{i}_AGE"), (now_ms as i64 / 1000 - t).max(0).to_string());
        }
        if let Some(f) = fresh {
            push(&mut out, &format!("SP_GP_SEC{i}_FRESH"), f);
        }
    }
    out
}

fn binding_keys<'a>(out: &mut Kv, snap: &Value, binding: Option<&str>, by_ref: &impl Fn(&str) -> Option<&'a Value>) {
    let Some(binding) = binding else {
        push(out, "SP_GP_BINDING", "-");
        return;
    };
    push(out, "SP_GP_BINDING", plain(binding));
    let step = in_flight(snap, binding);
    if let Some(i) = step {
        push(out, "SP_GP_STEP", plain(&format!("{} {}", i["action"].as_str().unwrap_or("?"), i["target"].as_str().unwrap_or("?"))));
        if let Some(at) = i["ack"]["at"].as_str().and_then(|a| a.get(11..16)) {
            push(out, "SP_GP_STEP_ACK", at);
        }
        if let Some(h) = i["horizon"].as_str() {
            push(out, "SP_GP_STEP_HORIZON", plain(h));
        }
    }
    let section = by_ref(binding);
    let moves = step.and_then(|i| i["moves"].as_str()).or_else(|| {
        let s = section?;
        s["actions"].as_array()?.iter().filter_map(|a| a["moves"].as_str()).find(|m| number(&s["status"][*m]["value"]).is_some())
    });
    if let (Some(m), Some(v)) = (moves, section.zip(moves).and_then(|(s, m)| number(&s["status"][m]["value"]))) {
        push(out, "SP_GP_DISTANCE", plain(&format!("{v} {}", m.replace('_', " "))));
    }
}

/// The binding section's newest intent not yet judged.
fn in_flight<'a>(snap: &'a Value, binding: &str) -> Option<&'a Value> {
    let prefix = format!("intents/{binding}/");
    snap["intents"]
        .as_array()?
        .iter()
        .filter(|e| e["key"].as_str().is_some_and(|k| k.starts_with(&prefix)))
        .map(|e| &e["intent"])
        .filter(|i| i["judgement"].is_null())
        .max_by_key(|i| i["taken_at"].as_str().unwrap_or(""))
}

/// The supervisor's merge quotes every value, so only a line break could escape it; `@` in a step's
/// `member@tip` target must survive, which the allowlist in `quoting::sanitize` would not allow.
fn plain(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

fn section_ref(s: &Value) -> String {
    format!("{}/{}", s["kind"].as_str().unwrap_or("?"), s["metadata"]["name"].as_str().unwrap_or("?"))
}

/// A JSON number as text, whole values without a fraction; `None` for anything that is not one.
fn number(v: &Value) -> Option<String> {
    let f = v.as_f64()?;
    Some(if f.fract() == 0.0 { format!("{f:.0}") } else { format!("{f:.1}") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::scripted::client;
    use serde_json::json;

    /// 2026-11-12T14:10:00Z.
    const NOW_MS: u64 = 1_794_492_600_000;

    fn section(kind: &str, name: &str, status: serde_json::Value, observed: Option<&str>, actions: serde_json::Value, distance: bool) -> serde_json::Value {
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
        let hold = json!([{ "name": "hold-member", "class": "local", "step": "s", "moves": "repeat_identity_open", "addresses": [], "expected_effect": 1.0, "horizon": "10m" }]);
        json!({
            "list_rev": 9,
            "undecodable": [],
            "knobs": {},
            "sections": [
                section("DwarfFleet", "pokebot", json!({ "repeat_identity_open": { "value": 1.0, "window": "1h" } }), Some("2026-11-12T14:09:48Z"), hold, true),
                section("Lifecycle", "all", json!({ "landed_24h": { "value": 80.0, "window": "24h" }, "goodput_rate_24h": { "value": 74.0, "window": "24h" } }), Some("2026-11-12T14:09:20Z"), json!([]), false),
                section("Alarms", "all", json!({}), None, json!([]), true),
            ],
            "intents": [
                { "key": "intents/DwarfFleet/pokebot/i1", "mod_rev": 3, "intent": { "action": "old", "target": "b-1@aaaa", "taken_at": "2026-11-12T13:00:00Z", "horizon": "5m", "moves": "repeat_identity_open", "judgement": { "result": "fulfilled" } } },
                { "key": "intents/DwarfFleet/pokebot/i2", "mod_rev": 8, "intent": { "action": "hold-member", "target": "b-17@3f2a", "taken_at": "2026-11-12T14:01:00Z", "horizon": "10m", "moves": "repeat_identity_open", "ack": { "at": "2026-11-12T14:02:11Z", "result": "applied" } } }
            ],
            "pass": {
                "n": 41, "at": "2026-11-12T12:09:45Z", "holder": "h", "mode": "acting", "list_rev": 8, "binding": "Alarms/all",
                "goodput": { "ratio": null, "rate_per_day": null },
                "gaps": [{ "section": "Alarms/all", "distance": 11.0, "score": 11.0 }],
                "ages": {
                    "DwarfFleet/pokebot": { "age_secs": 59, "freshness": { "state": "Fresh" }, "caught_up": true, "publish_latency": { "state": "undeclared" } },
                    "Lifecycle/all": { "age_secs": 59, "freshness": { "state": "Fresh" }, "caught_up": true, "publish_latency": { "state": "undeclared" } },
                    "Alarms/all": { "age_secs": 59, "freshness": { "state": "Fresh" }, "caught_up": true, "publish_latency": { "state": "undeclared" } }
                }
            }
        })
        .to_string()
    }

    fn keys(answer: &str) -> std::collections::HashMap<String, String> {
        let (c, _) = client(&[("section snapshot", 0, answer)]);
        keys_at(&c, NOW_MS).into_iter().collect()
    }

    #[test_id(tczwl22)]
    #[test]
    fn the_live_snapshot_becomes_goodput_rate_binding_and_the_step_in_flight() {
        let k = keys(&snapshot());
        let want = [
            ("SP_GP_RATE", "74"),
            ("SP_GP_BINDING", "DwarfFleet/pokebot"),
            ("SP_GP_DISTANCE", "1 repeat identity open"),
            ("SP_GP_STEP", "hold-member b-17@3f2a"),
            ("SP_GP_STEP_ACK", "14:02"),
            ("SP_GP_STEP_HORIZON", "10m"),
        ];
        for (key, v) in want {
            assert_eq!(k.get(key).map(String::as_str), Some(v), "{key}: {k:?}");
        }
    }

    #[test_id(tsu6riq)]
    #[test]
    fn each_section_carries_its_distance_age_and_freshness() {
        let k = keys(&snapshot());
        assert_eq!(k["SP_GP_SEC_N"], "3");
        let row = |i: usize| ["REF", "DIST", "AGE", "FRESH"].map(|f| k.get(&format!("SP_GP_SEC{i}_{f}")).cloned());
        assert_eq!(row(0), [Some("DwarfFleet/pokebot".into()), Some("1".into()), Some("12".into()), Some("fresh".into())]);
        assert_eq!(row(1), [Some("Lifecycle/all".into()), Some("-".into()), Some("40".into()), Some("fresh".into())], "a fresh section with no distance function declares none");
        assert_eq!(row(2), [Some("Alarms/all".into()), Some("1".into()), None, Some("stale".into())], "an unpublished section has no age, and is an open gap at the engine's distance for it");
    }

    #[test_id(tg0s58a)]
    #[test]
    fn landed_in_24h_is_the_lifecycle_sections_windowed_count() {
        assert_eq!(keys(&snapshot())["SP_LC_LANDED_24H"], "80");
        let warming = snapshot().replace(r#"{"value":80.0,"window":"24h"}"#, r#""WarmingUp""#);
        assert!(!keys(&warming).contains_key("SP_LC_LANDED_24H"), "a window still warming up is not a count");
    }

    #[test_id(tuqoky1)]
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

    #[test_id(t0moi92)]
    #[test]
    fn without_a_pass_record_the_live_rate_binding_and_section_rows_are_still_written() {
        let mut snap: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        snap["pass"] = serde_json::Value::Null;
        let k = keys(&snap.to_string());
        assert_eq!(k["SP_GP_RATE"], "74");
        assert_eq!(k["SP_GP_BINDING"], "DwarfFleet/pokebot");
        assert_eq!(k["SP_GP_SEC0_DIST"], "1");
        assert_eq!(k["SP_GP_SEC0_AGE"], "12");
        assert!(!k.contains_key("SP_GP_PASS_AT"), "the pass age is the task's last observe, never the record's: {k:?}");
    }

    #[test_id(tx5n1qe)]
    #[test]
    fn a_stale_pass_record_decides_neither_the_rate_nor_the_ages_nor_the_binding() {
        let mut snap: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        assert!(snap["pass"]["goodput"]["rate_per_day"].is_null() && snap["pass"]["ages"]["Lifecycle/all"]["age_secs"] == 59);
        snap["pass"]["binding"] = json!("Alarms/all");
        snap["pass"]["gaps"] = json!([{ "section": "Alarms/all", "distance": 11.0, "score": 11.0 }]);
        let k = keys(&snap.to_string());
        assert_eq!(k["SP_GP_RATE"], "74");
        assert_eq!(k["SP_GP_BINDING"], "DwarfFleet/pokebot");
        let observed = [("SP_GP_SEC0_AGE", "2026-11-12T14:09:48Z"), ("SP_GP_SEC1_AGE", "2026-11-12T14:09:20Z")];
        for (key, at) in observed {
            assert_eq!(k[key].parse::<i64>().unwrap(), NOW_MS as i64 / 1000 - parse_iso8601(at).unwrap(), "{key}");
        }
        assert!(!k.contains_key("SP_GP_PASS_AT"), "{k:?}");
    }

    #[test_id(tj8c4wm)]
    #[test]
    fn a_snapshot_the_engine_refuses_keeps_the_rate_and_ages_and_drops_the_binding_and_distances() {
        let mut snap: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        snap.as_object_mut().unwrap().remove("knobs");
        let k = keys(&snap.to_string());
        assert_eq!(k["SP_GP_RATE"], "74");
        assert_eq!(k["SP_GP_SEC0_AGE"], "12");
        assert_eq!(k["SP_GP_SEC0_FRESH"], "fresh");
        assert!(!k.contains_key("SP_GP_BINDING") && !k.keys().any(|key| key.ends_with("_DIST")), "{k:?}");
    }

    #[test_id(ttnac8d)]
    #[test]
    fn a_snapshot_that_cannot_be_read_writes_nothing() {
        let (c, _) = client(&[("section snapshot", 1, "")]);
        assert!(keys_at(&c, NOW_MS).is_empty());
        assert!(keys("not json").is_empty());
    }

    #[test_id(ts8j5ym)]
    #[test]
    fn a_pass_with_no_open_gap_has_no_binding_section() {
        let mut idle: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        idle["sections"][0]["section"]["distance"] = serde_json::Value::Null;
        idle["sections"][2]["section"]["distance"] = serde_json::Value::Null;
        idle["sections"][2]["section"]["metadata"]["observedAt"] = json!("2026-11-12T14:09:50Z");
        idle["sections"][2]["freshness"]["state"] = json!("Fresh");
        let k = keys(&idle.to_string());
        assert_eq!(k["SP_GP_BINDING"], "-");
        assert!(!k.contains_key("SP_GP_STEP") && !k.contains_key("SP_GP_DISTANCE"), "{k:?}");
    }

    #[test_id(ts6hzyf)]
    #[test]
    fn with_no_intent_in_flight_the_distance_comes_from_the_binding_sections_own_action() {
        let mut snap: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        snap["intents"][1]["intent"]["judgement"] = json!({ "result": "failed" });
        let k = keys(&snap.to_string());
        assert_eq!(k["SP_GP_DISTANCE"], "1 repeat identity open");
        assert!(!k.contains_key("SP_GP_STEP"), "every intent is judged: {k:?}");
    }

    #[test_id(t3m5kdz)]
    #[test]
    fn an_unparseable_observed_time_has_no_age_and_a_step_not_yet_acked_names_no_ack_time() {
        let mut snap: serde_json::Value = serde_json::from_str(&snapshot()).unwrap();
        snap["sections"][0]["section"]["metadata"]["observedAt"] = json!("yesterday");
        snap["intents"][1]["intent"]["ack"] = serde_json::Value::Null;
        let k = keys(&snap.to_string());
        assert!(!k.contains_key("SP_GP_SEC0_AGE"), "an unparseable time is no time: {k:?}");
        assert!(k.contains_key("SP_GP_STEP") && !k.contains_key("SP_GP_STEP_ACK"), "a step not yet acked names no ack time: {k:?}");
    }

    #[test_id(t8u637d)]
    #[test]
    fn a_line_break_in_a_value_cannot_start_a_second_key() {
        assert_eq!(plain("a\nSP_X=1"), "a SP_X=1");
        assert_eq!(number(&json!("x")), None);
        assert_eq!(number(&json!(0.25)).as_deref(), Some("0.2"));
    }
}
