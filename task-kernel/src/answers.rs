//! Reading a stream's own journal back: the carried state, and the request an outcome answers.

use runtime::event::*;
use serde::de::DeserializeOwned;

pub const WATCH_PUBLISH: &str = "watch.publish";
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
    let requested = answered_request(view, ev)?;
    serde_json::from_value(
        serde_json::from_str::<serde_json::Value>(&requested.kind.body).ok()?["spec"].clone(),
    )
    .ok()
}

/// Whether `ev` is the outcome of the effect named `observe` that its stream requested.
pub fn answers_observe(view: &Projection, ev: &Event, observe: &str) -> bool {
    answered_effect(view, ev).is_some_and(|n| n == observe)
}
