//! Reading a stream's own journal back: the carried state, and the request an outcome answers.

use runtime::event::*;
use serde::de::DeserializeOwned;

pub const WATCH_PUBLISH: &str = decider::PUBLISH;
/// The event a mail arrival is heard as.
pub const MAIL_ARRIVED: EventKindTag = "mail.arrived";
/// The sentinel pass task's name.
pub const SENTINEL_PASS: &str = "sentinel-pass";

/// The body of the latest `tag` event on `stream`, or the default before the first.
pub fn carried<T: DeserializeOwned + Default>(
    view: &Projection,
    stream: &StreamKey,
    tag: EventKindTag,
) -> T {
    view.events(stream)
        .iter()
        .rev()
        .find(|e| e.kind.tag == tag)
        .and_then(|e| serde_json::from_str(&e.kind.body).ok())
        .unwrap_or_default()
}

/// Whether `ev` ends an effect the process that asked did not live to hear: whether it ran is unknown.
pub fn lost_at_restart(ev: &Event) -> bool {
    ev.kind.tag == runtime::EFFECT_TIMED_OUT && ev.kind.body == runtime::engine::LOST_AT_RESTART
}

/// The name of the effect that `ev` is the outcome of, when its stream requested one.
pub fn answered_effect(view: &Projection, ev: &Event) -> Option<String> {
    let cause = ev.cause.as_ref()?;
    let requested = view
        .events(&ev.stream)
        .iter()
        .rev()
        .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)?;
    requested_name(requested)
}

/// The effect name an `effect.requested` event asked for.
pub fn requested_name(requested: &Event) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(&requested.kind.body).ok()?["spec"]["name"]
        .as_str()
        .map(str::to_string)
}

fn answered_request<'a>(view: &'a Projection, ev: &Event) -> Option<&'a Event> {
    let cause = ev.cause.as_ref()?;
    view.events(&ev.stream)
        .iter()
        .rev()
        .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)
}

/// The `at` (ms) of the request that `ev` is the outcome of, when its stream requested one.
pub fn answered_request_at(view: &Projection, ev: &Event) -> Option<u64> {
    answered_request(view, ev).map(|e| e.at)
}

/// The spec of the effect that `ev` is the outcome of, when its stream requested one.
pub fn answered_spec(view: &Projection, ev: &Event) -> Option<EffectSpec> {
    spec_of(answered_request(view, ev)?)
}

/// The spec an `effect.requested` or `effect.shadowed` event carries.
pub fn spec_of(request: &Event) -> Option<EffectSpec> {
    serde_json::from_value(
        serde_json::from_str::<serde_json::Value>(&request.kind.body).ok()?["spec"].clone(),
    )
    .ok()
}

/// Whether `ev` is the outcome of the effect named `observe` that its stream requested.
pub fn answers_observe(view: &Projection, ev: &Event, observe: &str) -> bool {
    answered_effect(view, ev).is_some_and(|n| n == observe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{event, requested, view};

    #[derive(Debug, Default, PartialEq, serde::Deserialize)]
    struct State {
        n: u32,
    }

    const STREAM: &str = "t.stream";

    fn key() -> StreamKey {
        StreamKey(STREAM.into())
    }

    fn asked(name: &str) -> Event {
        requested(STREAM, "req", &EffectSpec::keyed(name, "k", "the input", 5))
    }

    fn answer(tag: &str, body: &str, cause: &str) -> Event {
        event(STREAM, tag, body, 90, "ans", Some(cause))
    }

    #[test_id(ta6aj82)]
    #[test]
    fn the_carry_is_the_latest_state_event_and_the_default_before_the_first_or_when_unreadable() {
        let at =
            |n: u32, id: &str| event(STREAM, "t.state", &format!(r#"{{"n":{n}}}"#), 1, id, None);
        let v = view(&[
            at(1, "a"),
            event(STREAM, "other", "{}", 2, "b", None),
            at(2, "c"),
        ]);
        assert_eq!(carried::<State>(&v, &key(), "t.state"), State { n: 2 });
        assert_eq!(
            carried::<State>(&view(&[]), &key(), "t.state"),
            State::default()
        );
        let bad = view(&[
            at(1, "a"),
            event(STREAM, "t.state", "garbage", 2, "b", None),
        ]);
        assert_eq!(carried::<State>(&bad, &key(), "t.state"), State::default());
    }

    #[test_id(tv7ylut)]
    #[test]
    fn a_stream_reads_only_its_own_carry() {
        let v = view(&[event("other", "t.state", r#"{"n":5}"#, 1, "a", None)]);
        assert_eq!(carried::<State>(&v, &key(), "t.state"), State::default());
    }

    #[test_id(t88zspx)]
    #[test]
    fn only_a_timeout_the_restart_itself_caused_is_a_lost_effect() {
        let lost = answer(EFFECT_TIMED_OUT, runtime::engine::LOST_AT_RESTART, "req");
        assert!(lost_at_restart(&lost));
        assert!(!lost_at_restart(&answer(
            EFFECT_TIMED_OUT,
            "deadline",
            "req"
        )));
        assert!(!lost_at_restart(&answer(
            EFFECT_FAILED,
            runtime::engine::LOST_AT_RESTART,
            "req"
        )));
    }

    #[test_id(ts2zjhi)]
    #[test]
    fn an_outcome_names_the_effect_its_stream_requested() {
        let ans = answer(EFFECT_SUCCEEDED, "", "req");
        let v = view(&[asked("t.write"), ans.clone()]);
        assert_eq!(answered_effect(&v, &ans).as_deref(), Some("t.write"));
        assert_eq!(answered_request_at(&v, &ans), Some(1));
        let spec = answered_spec(&v, &ans).unwrap();
        assert_eq!(
            (spec.name.as_str(), spec.input.as_str(), spec.key.as_str()),
            ("t.write", "the input", "k")
        );
    }

    #[test_id(trss3ny)]
    #[test]
    fn an_outcome_with_no_request_on_its_stream_answers_nothing() {
        let ans = answer(EFFECT_SUCCEEDED, "", "req");
        let v = view(std::slice::from_ref(&ans));
        assert_eq!(answered_effect(&v, &ans), None);
        assert_eq!(answered_request_at(&v, &ans), None);
        assert!(answered_spec(&v, &ans).is_none());
        let uncaused = event(STREAM, EFFECT_SUCCEEDED, "", 3, "x", None);
        assert_eq!(
            answered_effect(&view(&[asked("t.write"), uncaused.clone()]), &uncaused),
            None
        );
        let wrong = answer(EFFECT_SUCCEEDED, "", "someone-elses");
        assert_eq!(
            answered_effect(&view(&[asked("t.write"), wrong.clone()]), &wrong),
            None
        );
    }

    #[test_id(t7ajw40)]
    #[test]
    fn a_request_on_another_stream_is_not_the_one_an_outcome_answers() {
        let theirs = requested("other", "req", &EffectSpec::probe("t.write", "", 1));
        let ans = answer(EFFECT_SUCCEEDED, "", "req");
        assert_eq!(answered_effect(&view(&[theirs, ans.clone()]), &ans), None);
    }

    #[test_id(td0e8xe)]
    #[test]
    fn an_outcome_answers_the_observe_probe_only_when_that_is_what_was_asked() {
        let ans = answer(EFFECT_SUCCEEDED, "", "req");
        let v = view(&[asked("t.observe"), ans.clone()]);
        assert!(answers_observe(&v, &ans, "t.observe"));
        assert!(!answers_observe(&v, &ans, "t.write"));
    }

    #[test_id(tn05z82)]
    #[test]
    fn a_requested_event_that_is_no_json_has_no_name() {
        let bad = event(STREAM, EFFECT_REQUESTED, "not json", 1, "req", None);
        assert_eq!(requested_name(&bad), None);
    }
}
