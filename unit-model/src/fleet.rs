//! The record a dwarf writes beside its pidfile when it starts, and the split of the live fleet
//! the scheduler's call pass counts from those records.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Who directed a `dwarf direct` call and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Direction {
    pub by: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartRecord {
    pub rune: String,
    /// The unit the dwarf runs under, as the unit listing names it; empty outside one.
    pub unit: String,
    /// `None` for a sweep, which holds no bead.
    pub bead: Option<String>,
    /// `None` for a pool or lane call.
    pub direction: Option<Direction>,
}

/// Where the start record of the dwarf whose pidfile is `pidfile` lives. It goes with the pidfile.
pub fn start_record(pidfile: &Path) -> PathBuf {
    pidfile.with_extension("start")
}

/// The live dwarves of one class, and the beads those that hold one hold.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Class {
    pub count: u32,
    pub beads: Vec<String>,
}

/// Every live dwarf the fleet ceiling counted on one pass, each in exactly one class.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Split {
    /// When the pass ran, in epoch milliseconds.
    pub at_ms: u64,
    pub pool: Class,
    pub directed: Class,
    pub lane: Class,
    /// Dwarves of no rune on the roster.
    pub other: Class,
    /// Roster-rune dwarves with no start record.
    pub unrecorded: Class,
}

impl Split {
    pub fn total(&self) -> u32 {
        [
            &self.pool,
            &self.directed,
            &self.lane,
            &self.other,
            &self.unrecorded,
        ]
        .iter()
        .map(|c| c.count)
        .sum()
    }
}
