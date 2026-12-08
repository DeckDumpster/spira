//! The retained `unit/<name>/ran` topic: how the last run of a user unit ended, said by the
//! listener that records the run.

use serde::{Deserialize, Serialize};

use crate::segment;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    pub unit: String,
    pub result: String,
    pub exit_code: Option<String>,
    pub exit_status: Option<i64>,
    pub ended_at: String,
    pub invocation_id: String,
}

impl Ran {
    pub fn clean(&self) -> bool {
        self.result == "success"
    }
}

/// How long the broker keeps an end: one-off units leave names nothing will say again.
pub const KEPT_SECS: u32 = 7 * 24 * 3600;

pub fn topic(unit: &str) -> String {
    format!("unit/{}/ran", segment(unit))
}

/// The filter hearing every unit `pattern` can match: a glob cannot be said inside one level.
pub fn filter(pattern: &str) -> String {
    if pattern.contains(['*', '?', '[']) {
        "unit/+/ran".into()
    } else {
        topic(pattern)
    }
}

/// The unit a [`topic`] is of.
pub fn unit_of(topic: &str) -> Option<&str> {
    topic
        .strip_prefix("unit/")?
        .strip_suffix("/ran")
        .filter(|u| !u.is_empty() && !u.contains('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::topics::filter_selects;

    #[test_id(tvdrypr)]
    #[test]
    fn a_units_filter_hears_its_own_topic_and_a_glob_hears_every_units() {
        let name = "spira-run-a_2db-k.service";
        assert_eq!(unit_of(&topic(name)), Some(name));
        assert!(filter_selects(&filter(name), &topic(name)));
        assert!(!filter_selects(&filter("other.service"), &topic(name)));
        assert!(filter_selects(&filter("*"), &topic(name)));
        assert!(filter_selects(&filter("spira-*"), &topic("x.service")));
        assert_eq!(unit_of("unit//ran"), None);
        assert_eq!(unit_of("bead/a/state"), None);
    }
}
