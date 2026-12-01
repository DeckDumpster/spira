//! The captured days on the simulator: what the Lifecycle section a reader would have
//! seen says about it, read back through the store. Every expectation is taken from the
//! fixtures. A whole-slice replay costs seconds, so its test is ignored by default; run it
//! with `--ignored`.

use sim::replay::checks;

#[test_id(tmf6jxj)]
#[test]
#[ignore = "slice-sized: costs seconds"]
fn the_lifecycle_sections_one_hour_rate_falls_below_its_day_rate_while_the_stacked_pointer_stands() {
    checks::the_lifecycle_sections_one_hour_rate_falls_below_its_day_rate_while_the_stacked_pointer_stands();
}
