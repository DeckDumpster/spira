use super::{Plan, Recorded};

pub struct Keyed;

impl Plan for Keyed {
    const DELIVERS_KEYS: bool = true;
}

pub type Decide = Recorded<Keyed>;
