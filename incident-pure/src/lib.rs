//! The parts of `incident` that decide without reading or writing anything, for its deciders.

pub mod alarms_pass;
pub mod file;

/// What a reconciler row's incident is referenced under, before the row's name.
pub const ROW_REFERENCE_PREFIX: &str = "reconciler:";
