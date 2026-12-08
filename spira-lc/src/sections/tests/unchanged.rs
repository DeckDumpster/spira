//! A publish that moves only `metadata.observedAt` commits nothing, and every read answers
//! the newer observation.

use super::*;
use crate::sections::rfc3339;
use spira_desired_state::section::parse_section;

fn at(r: &Rig<MemBackend>) -> String {
    rfc3339(r.clock.now_ms())
}

fn observed(r: &Rig<MemBackend>) -> String {
    let got = r.ok(&["section", "get", "Probe/a"], None);
    got["section"]["metadata"]["observedAt"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test_id(t1d55rl)]
#[test]
fn a_publish_that_moves_only_observed_at_commits_nothing_and_every_read_answers_it() {
    let r = rig();
    let head = r.head();
    r.publish(&status("a", 0, NOW));
    r.clock.advance(MIN);
    let second = at(&r);
    let answer = r.publish(&status("a", 0, &second));
    assert_eq!(r.head(), head + 1, "the store's head moved once");
    assert_eq!(
        (answer["published"].as_bool(), answer["generation"].as_u64()),
        (Some(true), Some(0)),
        "{answer}"
    );
    assert_eq!(observed(&r), second);
    let listed = r.ok(&["section", "list"], None);
    assert_eq!(
        listed["sections"][0]["section"]["metadata"]["observedAt"],
        second.as_str(),
        "{listed}"
    );
    let snap = r.ok(&["section", "snapshot"], None);
    assert_eq!(
        snap["sections"][0]["section"]["metadata"]["observedAt"],
        second.as_str(),
        "{snap}"
    );

    r.clock.advance(15 * MIN);
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(
        got["freshness"]["state"], "Fresh",
        "age is judged from the newer observation: {got}"
    );
}

#[test_id(t3gwwsx)]
#[test]
fn a_status_with_a_changed_condition_is_written_at_once_and_reads_its_own_observation() {
    let r = rig();
    r.publish(&status("a", 0, NOW));
    r.clock.advance(MIN);
    r.publish(&status("a", 0, &at(&r)));
    let head = r.head();
    let mut changed = status("a", 0, NOW);
    changed["status"]["conditions"][0]["status"] = json!("False");
    r.publish(&changed);
    assert_eq!(r.head(), head + 1);
    let got = r.ok(&["section", "get", "Probe/a"], None);
    assert_eq!(got["section"]["status"]["conditions"][0]["status"], "False");
    assert_eq!(
        observed(&r),
        NOW,
        "what was heard of the replaced status says nothing about this one"
    );
}

/// `status` as an owner of that cadence declares it.
fn slow(at: &str) -> Value {
    let mut s = status("a", 0, at);
    s["metadata"]["target_latency"] = json!("10m");
    s["metadata"]["max_age"] = json!("1h");
    s
}

#[test_id(tq8s2ew)]
#[test]
fn a_slow_owners_unchanged_publish_is_written_once_the_stored_observation_is_past_half_its_max_age()
{
    let r = rig();
    r.publish(&slow(NOW));
    let head = r.head();
    r.clock.advance(30 * MIN);
    r.publish(&slow(&at(&r)));
    assert_eq!(
        r.head(),
        head,
        "at half of max_age the stored copy still stands"
    );
    r.clock.advance(1_000);
    let late = at(&r);
    r.publish(&slow(&late));
    assert_eq!(r.head(), head + 1);
    let item = r.store.get("telemetry/sections/Probe/a").unwrap().unwrap();
    assert_eq!(item.value.data["metadata"]["observedAt"], late.as_str());
}

#[test_id(tmpaira)]
#[test]
fn a_prompt_owners_unchanged_publishes_commit_nothing_over_an_hour_and_read_fresh() {
    let r = rig();
    r.publish(&status("a", 0, NOW));
    let head = r.head();
    for _ in 0..60 {
        r.clock.advance(MIN);
        r.publish(&status("a", 0, &at(&r)));
    }
    assert_eq!(r.head(), head, "an unchanged section is no revision");
    assert_eq!(
        r.ok(&["section", "get", "Probe/a"], None)["freshness"]["state"],
        "Fresh"
    );
}

#[test_id(tagrft8)]
#[test]
fn a_prompt_owners_unchanged_section_is_still_renewed_before_its_ttl() {
    let r = rig();
    r.publish(&status("a", 0, NOW));
    let head = r.head();
    r.clock
        .advance((spira_desired_state::section::SECTION_TTL_SECS / 2 + 1) * 1_000);
    r.publish(&status("a", 0, &at(&r)));
    assert_eq!(r.head(), head + 1);
}

#[test_id(tjamjtt)]
#[test]
fn the_revision_a_publish_answered_is_accepted_by_the_next_unchanged_publish() {
    let r = rig();
    let first = r.ok(
        &[
            "section",
            "publish-status",
            "--actor",
            "probe",
            "--expect-rev",
            "0",
        ],
        Some(&status("a", 0, NOW)),
    );
    let mut rev = first["resourceVersion"].as_str().unwrap().to_string();
    for _ in 0..2 {
        r.clock.advance(MIN);
        let next = r.ok(
            &[
                "section",
                "publish-status",
                "--actor",
                "probe",
                "--expect-rev",
                &rev,
            ],
            Some(&status("a", 0, &at(&r))),
        );
        assert_eq!(next["resourceVersion"], rev.as_str(), "{next}");
        rev = next["resourceVersion"].as_str().unwrap().to_string();
    }
    assert_eq!(r.rev_of("Probe/a"), rev);
}

#[test_id(t9wsw58)]
#[test]
fn a_number_the_store_reads_back_inexactly_is_still_unchanged() {
    let inexact = (1..10_000u32)
        .map(|i| 1.0 / f64::from(i) * 100.0)
        .find(|x| serde_json::from_str::<f64>(&serde_json::to_string(x).unwrap()).unwrap() != *x)
        .expect("some f64 does not survive the store's JSON");
    let r = rig();
    let publish = |rev: &str, observed_at: &str| {
        let mut s = parse_section(&status("a", 0, observed_at)).unwrap();
        s.status.fields.insert(
            "depth".into(),
            json!({ "value": inexact, "window": "level" }),
        );
        let args: Vec<String> = ["--actor", "probe", "--expect-rev", rev]
            .map(String::from)
            .to_vec();
        let call = Call {
            heard: &r.heard,
            now_ms: r.clock.now_ms(),
            request: observed_at,
            metrics: &r.sink,
        };
        let (code, out) =
            crate::sections::render(crate::sections::publish(&r.store, &args, &call, s));
        assert_eq!(code, 0, "{out}");
    };
    publish("0", NOW);
    let head = r.head();
    r.clock.advance(MIN);
    publish(&r.rev_of("Probe/a"), &at(&r));
    assert_eq!(r.head(), head);
}

#[test_id(t1dr3oy)]
#[test]
fn a_spec_change_keeps_the_newest_observation_heard() {
    let r = rig();
    r.publish(&status("a", 0, NOW));
    r.clock.advance(MIN);
    let second = at(&r);
    r.publish(&status("a", 0, &second));
    r.apply_spec(&spec("a", 4.0));
    assert_eq!(observed(&r), second);
}

#[test_id(tmi18j4)]
#[test]
fn an_older_unchanged_publish_never_moves_the_answered_observation_back() {
    let r = rig();
    r.publish(&status("a", 0, NOW));
    r.clock.advance(2 * MIN);
    let newest = at(&r);
    r.publish(&status("a", 0, &newest));
    let older = rfc3339(r.clock.now_ms() - MIN);
    r.publish(&status("a", 0, &older));
    assert_eq!(observed(&r), newest);
}

#[test_id(tq4behf)]
#[test]
fn a_replayed_observation_past_half_its_max_age_commits_nothing() {
    let r = rig();
    r.publish(&slow(NOW));
    let head = r.head();
    r.clock.advance(31 * MIN);
    r.publish(&slow(NOW));
    assert_eq!(r.head(), head);
}
