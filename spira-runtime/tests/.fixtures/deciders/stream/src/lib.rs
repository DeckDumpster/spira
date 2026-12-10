use super::{Plan, Recorded};

pub struct Journaled;

impl Plan for Journaled {
    const HEARS: &'static [&'static str] = &["fixture.ping"];
}

pub type Decide = Recorded<Journaled>;
