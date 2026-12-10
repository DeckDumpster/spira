//! A watchd row's mail as the effect its runner sends.

use runtime::event::EffectSpec;

pub use watcher_pure::alert::Alert;

/// An [`Alert`] as the effect whose runner sends it.
pub trait AlertEffect {
    fn effect(&self, name: &str, key: String, deadline_ms: u64) -> EffectSpec;
}

impl AlertEffect for Alert {
    fn effect(&self, name: &str, key: String, deadline_ms: u64) -> EffectSpec {
        EffectSpec::keyed(
            name,
            key,
            serde_json::to_string(self).unwrap_or_default(),
            deadline_ms,
        )
    }
}
