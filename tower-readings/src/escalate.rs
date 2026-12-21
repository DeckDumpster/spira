//! Whether a held alarm's reading has ended, judged from one sweep's data.

use crate::data::SweepData;

pub const FAILED_UNIT_PREFIX: &str = "incident:failed-unit-";

pub fn failed_unit_ended(d: &SweepData, reference: &str) -> bool {
    let Some(unit) = reference.strip_prefix(FAILED_UNIT_PREFIX) else {
        return false;
    };
    d.failed_units
        .as_ref()
        .is_some_and(|units| !units.iter().any(|u| u == unit))
}
