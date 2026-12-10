use super::{Plan, Recorded};

pub struct Fetching;

impl Plan for Fetching {
    const REQUESTS: &'static [&'static str] = &["fixture.fetch", "fixture.say"];
}

pub type Decide = Recorded<Fetching>;
