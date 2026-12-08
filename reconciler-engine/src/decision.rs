//! What a store write to a section carries that a task decides from, so a rewrite that carries
//! nothing new wakes no task.

use serde_json::Value;
use spira_desired_state::section::{parse_duration, parse_rfc3339, parse_section};
use spira_desired_state::sections::host;

/// One stored section as the tasks decide from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub fingerprint: String,
    pub observed_secs: Option<u64>,
    pub max_age_secs: Option<u64>,
}

/// `section` (a stored section's `data`) as decided from, or `None` for a kind every write of which counts.
pub fn decision_of(section: &Value) -> Option<Decision> {
    let s = parse_section(section).ok()?;
    if s.kind != host::NAME {
        return None;
    }
    Some(Decision {
        fingerprint: host::decision(&s).to_string(),
        observed_secs: s.metadata.observed_at.as_deref().and_then(parse_rfc3339),
        max_age_secs: s.metadata.max_age.as_deref().and_then(parse_duration),
    })
}

impl Decision {
    /// Whether a write of `self` after one that held `prev` is a change to decide from: its fields differ, or the
    /// section went a whole `max_age` unobserved, so it was stale in between.
    pub fn moves(&self, prev: &Decision) -> bool {
        if self.fingerprint != prev.fingerprint {
            return true;
        }
        match (prev.observed_secs, self.observed_secs, prev.max_age_secs) {
            (Some(was), Some(now), Some(max_age)) => now.saturating_sub(was) > max_age,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn host(io: f64, observed: &str, io_pressure: &str) -> Value {
        json!({
            "apiVersion": "spira/v1", "kind": host::NAME,
            "metadata": { "name": host::SECTION, "owner": host::OWNER, "observedAt": observed, "target_latency": "5m", "max_age": "15m" },
            "status": {
                "observedGeneration": 0,
                "conditions": [{ "type": host::IO_PRESSURE, "status": io_pressure, "reason": "r", "lastTransitionTime": "2026-11-13T07:28:49Z" }],
                host::SCRATCH: { "value": 0.5, "window": "level" },
                host::WORKTREES: { "value": 0.5, "window": "level" },
                host::ROOT: { "value": 0.5, "window": "level" },
                host::IO: { "value": io, "window": "5m" },
                host::CERTIFY_PAR: { "value": 2.0, "window": "level" },
            },
            "distance": { "fn": host::DISTANCE, "open": host::OPEN, "close": host::CLOSE },
            "actions": host::actions(),
        })
    }

    fn moves(prev: Value, next: Value) -> bool {
        decision_of(&next)
            .unwrap()
            .moves(&decision_of(&prev).unwrap())
    }

    #[test_id(tn4q8vd)]
    #[test]
    fn a_host_rewrite_that_moves_only_its_observation_and_a_reading_under_its_spec_decides_nothing_new(
    ) {
        assert!(!moves(
            host(9.4, "2026-12-04T14:00:05Z", "False"),
            host(6.3, "2026-12-04T14:02:05Z", "False")
        ));
    }

    #[test_id(tr8c2xk)]
    #[test]
    fn a_host_reading_that_crosses_its_spec_a_flipped_condition_or_a_lapsed_observation_decides_something_new(
    ) {
        let calm = host(9.4, "2026-12-04T14:00:05Z", "False");
        assert!(
            moves(calm.clone(), host(60.0, "2026-12-04T14:02:05Z", "False")),
            "the distance moved"
        );
        assert!(
            moves(
                host(60.0, "2026-12-04T14:00:05Z", "False"),
                host(70.0, "2026-12-04T14:02:05Z", "False")
            ),
            "the distance moved again"
        );
        assert!(
            moves(calm.clone(), host(9.4, "2026-12-04T14:02:05Z", "True")),
            "a condition flipped"
        );
        assert!(
            moves(calm, host(9.4, "2026-12-04T14:20:05Z", "False")),
            "it was stale between"
        );
    }

    #[test_id(tm1b6ph)]
    #[test]
    fn only_a_kind_with_a_declared_decision_is_judged_and_the_rest_always_count() {
        let mut other = host(1.0, "2026-12-04T14:00:05Z", "False");
        other["kind"] = json!("Probe");
        assert_eq!(decision_of(&other), None);
        assert_eq!(decision_of(&json!({ "not": "a section" })), None);
    }
}
