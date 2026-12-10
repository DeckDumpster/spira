//! What a publish pass does about the publish pull request, from how the forge shows it.

use crate::queue_step::normalize_status;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settle {
    Wait,
    Supersede,
    Retire,
    Open,
    /// The run's suites job was cancelled or timed out on the same head: run the whole workflow again.
    Rerun,
    /// The rerun was untested too: tell a human, once.
    Alarm,
    /// Already alarmed; the record waits for a hand.
    Parked,
    /// No gate run on the branch past the bound and local has not moved: start its CI once.
    StartCi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pr {
    Open { ci: Ci, behind: bool, tries: u8 },
    Gone,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ci {
    Green,
    Red,
    /// The branch was never tested (a provision fault): its CI says nothing about the head.
    Untested,
    Pending,
    /// The forge listed the branch's gate runs and there were none. `past`: the bound since the
    /// PR opened (or its CI was started) has run out; `started`: Spira already started its CI.
    NoRun {
        past: bool,
        started: bool,
    },
}

pub fn ci_of(status: &str) -> Ci {
    match normalize_status(status.lines().next().unwrap_or("").trim()) {
        "green" => Ci::Green,
        "red" => Ci::Red,
        "harness_fault" => Ci::Untested,
        _ if status.lines().any(|l| l.starts_with("no-run: ")) => Ci::NoRun {
            past: false,
            started: false,
        },
        _ => Ci::Pending,
    }
}

/// `tries`: 0 never rerun, 1 rerun once, 2 and alarmed. A PR whose CI is not concluded, or
/// concluded green, is left to the verdict pass; only a concluded-red or untested head that local
/// has moved past is superseded.
pub fn decide(pr: Option<Pr>) -> Settle {
    match pr {
        None => Settle::Open,
        Some(Pr::Gone) => Settle::Retire,
        Some(Pr::Unknown) => Settle::Wait,
        Some(Pr::Open {
            ci: Ci::Red | Ci::Untested,
            behind: true,
            ..
        }) => Settle::Supersede,
        Some(Pr::Open {
            ci: Ci::NoRun { past: true, .. },
            behind: true,
            ..
        }) => Settle::Supersede,
        Some(Pr::Open {
            ci:
                Ci::NoRun {
                    past: true,
                    started: false,
                },
            ..
        }) => Settle::StartCi,
        Some(Pr::Open {
            ci: Ci::NoRun { past: true, .. },
            ..
        }) => Settle::Parked,
        Some(Pr::Open {
            ci: Ci::Untested,
            tries: 0,
            ..
        }) => Settle::Rerun,
        Some(Pr::Open {
            ci: Ci::Untested,
            tries: 1,
            ..
        }) => Settle::Alarm,
        Some(Pr::Open {
            ci: Ci::Untested, ..
        }) => Settle::Parked,
        Some(Pr::Open { .. }) => Settle::Wait,
    }
}
