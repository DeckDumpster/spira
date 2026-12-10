use decider::Watch;

use super::{Plan, Recorded};

pub struct Arriving;

impl Plan for Arriving {
    const ARRIVALS: &'static [Watch] = &[Watch::Path("FIXTURE_DIR")];
}

pub type Decide = Recorded<Arriving>;
