//! The retained `cost/units` topic: what the units that ended in the last hour used, by whose work
//! they did, said by the listener that reads each unit's counters as it ends.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::topics::UNIT_COSTS;

pub const STRETCH_S: i64 = 3600;

/// Whose work a unit did. A session's and a round's builds and tests run inside its unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    Spira,
    Sessions,
    Tests,
    Builds,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Spira, Group::Sessions, Group::Tests, Group::Builds];

    pub fn name(self) -> &'static str {
        match self {
            Group::Spira => "spira",
            Group::Sessions => "sessions",
            Group::Tests => "tests",
            Group::Builds => "builds",
        }
    }
}

/// The group of `unit`; `None` for a unit that is not Spira's to count.
pub fn group(unit: &str) -> Option<Group> {
    if let Some((task, _)) = unit_model::parse_unit_name(unit) {
        return Some(match task.as_str() {
            "sentinel-call" => Group::Sessions,
            "gate.worker" => Group::Tests,
            t if t == "batcher" || t.starts_with("batcher.") => Group::Builds,
            _ => Group::Spira,
        });
    }
    let starts = |prefixes: &[&str]| prefixes.iter().any(|p| unit.starts_with(p));
    if starts(&["spira-dwarf-", "concierge"]) {
        Some(Group::Sessions)
    } else if starts(&["spira-testenv-", "spira-gate-quota-", "libpod-"]) {
        Some(Group::Tests)
    } else if starts(&["spira-round-"]) {
        Some(Group::Builds)
    } else if starts(&["spira-", "cockpit-", "lc-", "dolt-"]) {
        Some(Group::Spira)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Used {
    pub units: u64,
    pub cpu_usec: u64,
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Units with a counter that could not be read: the sums are then short.
    pub cpu_unread: u64,
    pub disk_unread: u64,
}

impl Used {
    pub fn of(cpu_usec: Option<u64>, read_bytes: Option<u64>, write_bytes: Option<u64>) -> Used {
        Used {
            units: 1,
            cpu_usec: cpu_usec.unwrap_or(0),
            read_bytes: read_bytes.unwrap_or(0),
            write_bytes: write_bytes.unwrap_or(0),
            cpu_unread: u64::from(cpu_usec.is_none()),
            disk_unread: u64::from(read_bytes.is_none() || write_bytes.is_none()),
        }
    }

    pub fn add(&mut self, o: Used) {
        self.units += o.units;
        self.cpu_usec += o.cpu_usec;
        self.read_bytes += o.read_bytes;
        self.write_bytes += o.write_bytes;
        self.cpu_unread += o.cpu_unread;
        self.disk_unread += o.disk_unread;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Minute {
    pub at: i64,
    pub group: Group,
    pub used: Used,
}

/// Sums by minute of end, so the stretch is right whenever it is read, with nothing new ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Costs {
    /// From when ends have been listened for.
    pub since: i64,
    pub minutes: Vec<Minute>,
}

impl Costs {
    pub fn listening_since(since: i64) -> Costs {
        Costs {
            since,
            minutes: Vec::new(),
        }
    }

    pub fn add(&mut self, unit: &str, ended: i64, used: Used) {
        let Some(group) = group(unit) else {
            return;
        };
        let at = ended - ended.rem_euclid(60);
        let newest = self.minutes.iter().map(|m| m.at).fold(at, i64::max);
        self.minutes.retain(|m| m.at > newest - STRETCH_S);
        if at <= newest - STRETCH_S {
            return;
        }
        match self
            .minutes
            .iter_mut()
            .find(|m| m.at == at && m.group == group)
        {
            Some(m) => m.used.add(used),
            None => self.minutes.push(Minute { at, group, used }),
        }
    }

    /// The seconds the sums at `now` cover, and each group's sum.
    pub fn over(&self, now: i64) -> (i64, BTreeMap<Group, Used>) {
        let from = self.since.max(now - STRETCH_S);
        let mut out: BTreeMap<Group, Used> = Group::ALL
            .map(|g| (g, Used::default()))
            .into_iter()
            .collect();
        for m in self.minutes.iter().filter(|m| m.at + 60 > from) {
            out.entry(m.group).or_default().add(m.used);
        }
        ((now - from).max(0), out)
    }
}

/// The costs retained on the broker at `socket`, from the one subscription this process keeps.
pub fn read(socket: &Path) -> Result<Costs, String> {
    let held = crate::cockpit::retained(socket, UNIT_COSTS)?
        .ok_or_else(|| format!("nothing is retained on {UNIT_COSTS}"))?;
    serde_json::from_slice(&held).map_err(|e| format!("{UNIT_COSTS} does not hold costs: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    // covers: UC-cockpit-observability-56
    #[test_id(tni66cq)]
    #[test]
    fn a_unit_is_counted_under_whose_work_it_did_and_a_stranger_not_at_all() {
        let group_of = |u: &str| group(u).map(Group::name);
        assert_eq!(
            group_of("spira-run-sentinel_2dcall-builder_2d1_2d1.service"),
            Some("sessions")
        );
        assert_eq!(group_of("spira-run-gate.worker-0.service"), Some("tests"));
        assert_eq!(group_of("spira-round-r-1.scope"), Some("builds"));
        assert_eq!(
            group_of("spira-run-landing_2dstart-landing.service"),
            Some("spira")
        );
        assert_eq!(group_of("spira-lc-prod.service"), Some("spira"));
        assert_eq!(group_of("tmux-spawn-1.scope"), None);
    }

    // covers: UC-cockpit-observability-56
    #[test_id(txqehmm)]
    #[test]
    fn the_sums_cover_the_last_hour_of_ends_and_name_what_was_not_read() {
        let mut c = Costs::listening_since(1_000);
        c.add(
            "spira-a.service",
            10_000,
            Used::of(Some(5), Some(1), Some(2)),
        );
        c.add("spira-b.service", 10_010, Used::of(Some(7), None, None));
        let (stretch, sums) = c.over(10_100);
        assert_eq!(stretch, STRETCH_S);
        let spira = sums[&Group::Spira];
        assert_eq!((spira.units, spira.cpu_usec, spira.disk_unread), (2, 12, 1));
        assert_eq!(c.over(20_000).1[&Group::Spira], Used::default());
        c.add(
            "spira-c.service",
            20_000,
            Used::of(Some(1), Some(0), Some(0)),
        );
        assert_eq!(c.minutes.len(), 1);
    }
}
