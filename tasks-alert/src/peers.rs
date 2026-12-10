//! What the alert tasks read of other components' records: the off-box shipper's last drain.

use serde::Deserialize;

/// `ship-dir/last-drain.json`, the last upload pass of the off-box shipper.
pub const LAST_DRAIN: &str = "last-drain.json";

// batch-job: one upload, bounded by the object's size, not a round trip
pub const PUT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(300);

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct LastDrain {
    pub at_ms: u64,
    pub kind: String,
    pub uploaded: u64,
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t35gwd8)]
    #[test]
    fn a_last_drain_with_missing_fields_reads_with_defaults() {
        let d: LastDrain = serde_json::from_str(r#"{"at_ms":5,"uploaded":2}"#).unwrap();
        assert_eq!(d.at_ms, 5);
        assert_eq!(d.uploaded, 2);
        assert_eq!(d.error, None);
        assert_eq!(d.kind, "");
    }
}
