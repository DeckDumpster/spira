use decider::{Root, Watch};

use super::{Plan, Recorded};

pub struct PerRepo;

impl Plan for PerRepo {
    const WATCHES: &'static [Watch] = &[
        Watch::EachRepo(Root::Run, "fixture-rounds"),
        Watch::EachRepo(Root::Queue, ""),
    ];
}

pub type Decide = Recorded<PerRepo>;
